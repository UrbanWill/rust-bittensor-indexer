//! The `FixtureSource`, which serves recorded blocks to `Chain` with no node.

use bt_domain::{BlockHash, BlockNumber, BlockRef, SpecAt, SpecVersion};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::num::NonZeroU32;
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use subxt::ext::codec::Encode;

use super::calls::Calls;
use super::{Entry, Fixture, FixtureError, Hex, Specs, metadata_path, state_path};
use crate::runtimes::{METADATA_AT_VERSION, METADATA_VERSIONS};
use crate::source::method;
use crate::{
    BlockSource, Call, ChainError, Gate, RuntimeCall, StoragePage, StorageQuery, VersionTable,
};

/// A `BlockSource` that answers from recorded fixtures, with no node.
///
/// It answers only what the fixtures recorded, and anything else is an error, never an absent
/// value. It serves metadata by spec from the metadata files. The parent of a recorded block is a
/// block with a zero hash whose two specs are the recorded block's `executed_by`, which is all
/// `Chain::metadata` needs to fetch the storage metadata.
///
/// With a spec table from `with_specs`, it also answers every block the table covers, and the
/// runtime code hash of each.
///
/// For tests of the code that drives reads, `synthetic` makes blocks with no files behind them,
/// `with_latency`, `panic_at`, and `fail_at` make calls slow, fatal, or failing, and `calls`,
/// `in_flight`, and `max_in_flight` count the calls. A call is one `BlockSource` method call
/// about a block, and `take_asked` gives the block of each. `set_head` moves the finalized head.
/// `with_clock` gives every block a time, and `with_metadata` the metadata to decode it with.
/// `with_page_cap` cuts each page of a paged read short.
pub struct FixtureSource {
    blocks: BTreeMap<BlockNumber, Fixture>,
    metadata: HashMap<SpecVersion, Vec<u8>>,
    specs: Option<VersionTable>,
    served: Mutex<Vec<(BlockNumber, SpecVersion)>>,
    head: Mutex<Option<BlockNumber>>,
    clock: Option<fn(BlockNumber) -> u64>,
    page_cap: Option<NonZeroU32>,
    calls: Calls,
}

/// The storage key of `Timestamp.Now`: `twox128("Timestamp")` then `twox128("Now")`.
const TIMESTAMP_NOW: [u8; 32] = [
    0xf0, 0xc3, 0x65, 0xc3, 0xcf, 0x59, 0xd6, 0x71, 0xeb, 0x72, 0xda, 0x0e, 0x7a, 0x41, 0x13, 0xc4,
    0x9f, 0x1f, 0x05, 0x15, 0xf4, 0x62, 0xcd, 0xcf, 0x84, 0xe0, 0xf1, 0xd6, 0x04, 0x5d, 0xfc, 0xbb,
];

impl FixtureSource {
    /// The one storage key of a `synthetic` block.
    pub const SYNTHETIC_KEY: &'static [u8] = b"synthetic";

    /// Loads `<dir>/state/<case>.json` for each of `cases`, and `<dir>/metadata/<spec>.scale` for
    /// each spec they name. Two cases that record the same block are a `Collision`.
    pub fn load(dir: &Path, cases: &[&str]) -> Result<FixtureSource, FixtureError> {
        let fixtures = cases
            .iter()
            .map(|case| read_fixture(&state_path(dir, case)))
            .collect::<Result<Vec<_>, _>>()?;
        let specs: BTreeSet<SpecVersion> = fixtures
            .iter()
            .flat_map(|f| [f.spec.executed_by, f.spec.state])
            .map(SpecVersion::new)
            .collect();
        let metadata = specs
            .into_iter()
            .map(|spec| {
                let path = metadata_path(dir, spec);
                let bytes = fs::read(&path).map_err(|source| FixtureError::Io { path, source })?;
                Ok((spec, bytes))
            })
            .collect::<Result<_, _>>()?;
        Self::new(fixtures, metadata)
    }

    fn new(
        fixtures: Vec<Fixture>,
        metadata: HashMap<SpecVersion, Vec<u8>>,
    ) -> Result<FixtureSource, FixtureError> {
        let mut blocks = BTreeMap::new();
        for fixture in fixtures {
            let block = fixture.block;
            if blocks.insert(BlockNumber::new(block), fixture).is_some() {
                return Err(FixtureError::Collision(block));
            }
        }
        Ok(FixtureSource {
            blocks,
            metadata,
            specs: None,
            served: Mutex::default(),
            head: Mutex::default(),
            clock: None,
            page_cap: None,
            calls: Calls::default(),
        })
    }

    /// Makes up one block for each number in `blocks`, for a test that needs many blocks and
    /// decodes none. Each block has a zero hash, runs under spec 0, for which no metadata is
    /// loaded, and holds one storage key, `SYNTHETIC_KEY`, whose value is the block's number as
    /// a SCALE `u32`.
    pub fn synthetic(blocks: RangeInclusive<BlockNumber>) -> FixtureSource {
        let blocks = (blocks.start().get()..=blocks.end().get())
            .map(|n| {
                let fixture = Fixture {
                    block: n,
                    hash: Hex([0; 32]),
                    spec: Specs {
                        executed_by: 0,
                        state: 0,
                    },
                    storage: vec![Entry {
                        key: Hex(Self::SYNTHETIC_KEY.to_vec()),
                        value: Some(Hex(n.encode())),
                    }],
                    prefixes: vec![],
                    calls: vec![],
                };
                (BlockNumber::new(n), fixture)
            })
            .collect();
        FixtureSource {
            blocks,
            metadata: HashMap::new(),
            specs: None,
            served: Mutex::default(),
            head: Mutex::default(),
            clock: None,
            page_cap: None,
            calls: Calls::default(),
        }
    }

    /// Serves the chain's specs from `table`: a block that no fixture records gets a zero hash and
    /// the specs `table` gives it, and a block's runtime code hash stands for the spec of its state,
    /// since the code changes exactly when the spec does.
    pub fn with_specs(self, table: VersionTable) -> FixtureSource {
        FixtureSource {
            specs: Some(table),
            ..self
        }
    }

    /// Gives every block a time: `Timestamp.Now` at block `n` is `ms_at(n)` milliseconds, for a
    /// block that records no time of its own. With a spec table, that covers each block of the
    /// table. `Chain::timestamp` decodes the value with the metadata of the block's executing
    /// spec, which `load` or `with_metadata` gives.
    pub fn with_clock(mut self, ms_at: fn(BlockNumber) -> u64) -> FixtureSource {
        self.clock = Some(ms_at);
        self
    }

    /// Serves `bytes` as the metadata of `spec`, as `<dir>/metadata/<spec>.scale` holds them.
    /// A `synthetic` block runs spec 0.
    pub fn with_metadata(mut self, spec: SpecVersion, bytes: Vec<u8>) -> FixtureSource {
        self.metadata.insert(spec, bytes);
        self
    }

    /// Returns at most `cap` keys for a page of a paged read, however many the read asks for,
    /// as a provider that caps `state_getKeysPaged` below the node's 1,000 does.
    pub fn with_page_cap(mut self, cap: NonZeroU32) -> FixtureSource {
        self.page_cap = Some(cap);
        self
    }

    /// Answers each call after a wait in `latency`. The wait is fixed for a block and differs
    /// between blocks, so a later block often answers before an earlier one.
    pub fn with_latency(mut self, latency: RangeInclusive<Duration>) -> FixtureSource {
        self.calls.latency = Some(latency);
        self
    }

    /// Panics in each call about `block`, after the call's wait, as a bug in a read would.
    pub fn panic_at(mut self, block: BlockNumber) -> FixtureSource {
        self.calls.panic_at = Some(block);
        self
    }

    /// Fails each call about `block` with a lost connection, after the call's wait, as a node
    /// that stays away would. A lost connection is an error the caller retries.
    pub fn fail_at(mut self, block: BlockNumber) -> FixtureSource {
        self.calls.fail_at = Some(block);
        self
    }

    /// Makes block `n` the finalized head from now on, as a chain that moved on would. Until the
    /// first call the head is the highest block. A head that no fixture records is an error of
    /// `finalized_head`.
    pub fn set_head(&self, n: BlockNumber) {
        *self.head.lock().unwrap_or_else(PoisonError::into_inner) = Some(n);
    }

    /// Returns the block of each call the source has received since the last `take_asked`, in
    /// the order the calls began.
    pub fn take_asked(&self) -> Vec<BlockNumber> {
        self.calls.take_asked()
    }

    /// Returns how many calls the source has received.
    pub fn calls(&self) -> u64 {
        self.calls.received()
    }

    /// Returns how many calls wait for their answer now. A call whose caller was dropped or
    /// aborted no longer counts.
    pub fn in_flight(&self) -> usize {
        self.calls.in_flight()
    }

    /// Returns the most calls that waited for their answer at one time.
    pub fn max_in_flight(&self) -> usize {
        self.calls.max_in_flight()
    }

    /// Returns the block and spec of each metadata it served, in order.
    pub fn served(&self) -> Vec<(BlockNumber, SpecVersion)> {
        self.served
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn block_at(&self, method: &'static str, n: BlockNumber) -> Result<BlockRef, ChainError> {
        if let Some(fixture) = self.blocks.get(&n) {
            return Ok(fixture.at());
        }
        if let Some(spec) = self.specs.as_ref().and_then(|table| table.spec_at(n)) {
            return Ok(BlockRef {
                number: n,
                hash: BlockHash([0; 32]),
                spec,
            });
        }
        let child = n
            .next()
            .and_then(|child| self.blocks.get(&child))
            .ok_or(ChainError::BlockNotFound { method, block: n })?;
        let e = SpecVersion::new(child.spec.executed_by);
        Ok(BlockRef {
            number: n,
            hash: BlockHash([0; 32]),
            spec: SpecAt {
                executed_by: e,
                state: e,
            },
        })
    }

    fn state_spec(&self, method: &'static str, n: BlockNumber) -> Result<SpecVersion, ChainError> {
        if let Some(fixture) = self.blocks.get(&n) {
            return Ok(SpecVersion::new(fixture.spec.state));
        }
        match self.specs.as_ref().and_then(|table| table.state(n)) {
            Some(spec) => Ok(spec),
            None => self.block_at(method, n).map(|at| at.spec.state),
        }
    }

    /// Whether a fixture records `key` at block `n`.
    fn records(&self, n: BlockNumber, key: &[u8]) -> bool {
        self.blocks
            .get(&n)
            .is_some_and(|fixture| fixture.storage.iter().any(|e| e.key.0 == key))
    }

    fn fixture(&self, method: &'static str, at: BlockRef) -> Result<&Fixture, ChainError> {
        self.blocks
            .get(&at.number)
            .ok_or(ChainError::BlockNotFound {
                method,
                block: at.number,
            })
    }

    /// A node finds a block by the hash a read sends, so a read whose hash is not the one this
    /// source gives the block's number is an error.
    fn check_hash(&self, method: &'static str, at: BlockRef) -> Result<(), ChainError> {
        let served = self.block_at(method, at.number)?.hash;
        if at.hash != served {
            return Err(ChainError::unexpected(format!(
                "block {} has the hash {served:?}, and the read sent {:?}",
                at.number, at.hash
            )));
        }
        Ok(())
    }

    fn metadata(&self, spec: SpecVersion) -> Result<(u32, &[u8]), ChainError> {
        let bytes = self.metadata.get(&spec).ok_or_else(|| {
            ChainError::unexpected(format!("no metadata is loaded for spec {spec}"))
        })?;
        // `RuntimeMetadataPrefixed` is the magic `meta`, then the version byte.
        let version = bytes
            .strip_prefix(b"meta")
            .and_then(|rest| rest.first())
            .ok_or_else(|| {
                ChainError::unexpected(format!("the metadata of spec {spec} has no `meta` prefix"))
            })?;
        Ok((u32::from(*version), bytes))
    }
}

fn read_fixture(path: &Path) -> Result<Fixture, FixtureError> {
    let text = fs::read_to_string(path).map_err(|source| FixtureError::Io {
        path: path.to_owned(),
        source,
    })?;
    serde_json::from_str(&text).map_err(|source| FixtureError::Json {
        path: path.to_owned(),
        source,
    })
}

impl FixtureSource {
    async fn answer_finalized_head(&self) -> Result<BlockRef, ChainError> {
        let set = *self.head.lock().unwrap_or_else(PoisonError::into_inner);
        let head = match set {
            Some(n) => self.blocks.get(&n),
            None => self.blocks.values().next_back(),
        };
        let head = head
            .map(Fixture::at)
            .ok_or_else(|| ChainError::unexpected("no fixture records the finalized head"))?;
        let _call = self
            .calls
            .begin(method::GET_FINALIZED_HEAD, head.number)
            .await?;
        Ok(head)
    }

    async fn answer_block_ref(&self, n: BlockNumber) -> Result<BlockRef, ChainError> {
        let method = method::GET_BLOCK_HASH;
        let _call = self.calls.begin(method, n).await?;
        self.block_at(method, n)
    }

    async fn answer_storage(
        &self,
        at: BlockRef,
        q: StorageQuery,
    ) -> Result<StoragePage, ChainError> {
        let method = q.method();
        let _call = self.calls.begin(method, at.number).await?;
        self.check_hash(method, at)?;
        let pair = |e: &Entry| (e.key.0.clone(), e.value.as_ref().map(|v| v.0.clone()));
        if let (StorageQuery::Keys(keys), Some(ms_at)) = (&q, self.clock)
            && keys.as_slice() == [TIMESTAMP_NOW.to_vec()]
            && !self.records(at.number, &TIMESTAMP_NOW)
        {
            let now = ms_at(at.number).encode();
            return Ok(StoragePage {
                entries: vec![(TIMESTAMP_NOW.to_vec(), Some(now))],
            });
        }
        let fixture = self.fixture(method, at)?;
        let entries = match q {
            StorageQuery::Keys(keys) => keys
                .iter()
                .map(|key| {
                    let listed = fixture
                        .prefixes
                        .iter()
                        .flat_map(|p| p.pages.iter().flatten());
                    fixture
                        .storage
                        .iter()
                        .chain(listed.filter(|e| e.value.is_some()))
                        .find(|e| e.key.0 == *key)
                        .map(pair)
                        .ok_or_else(|| {
                            ChainError::unexpected(format!(
                                "block {} has no recorded key 0x{}",
                                at.number,
                                hex::encode(key)
                            ))
                        })
                })
                .collect::<Result<_, _>>()?,
            StorageQuery::Prefix {
                prefix,
                start,
                page,
            } => {
                let recorded = fixture
                    .prefixes
                    .iter()
                    .find(|p| p.prefix.0 == prefix)
                    .ok_or_else(|| {
                        ChainError::unexpected(format!(
                            "block {} has no recorded prefix 0x{}",
                            at.number,
                            hex::encode(&prefix)
                        ))
                    })?;
                let served = self.page_cap.map_or(page, |cap| page.min(cap.get()));
                recorded
                    .pages
                    .iter()
                    .flatten()
                    .filter(|e| start.as_ref().is_none_or(|start| e.key.0 > *start))
                    .take(usize::try_from(served).unwrap_or(usize::MAX))
                    .map(|e| (e.key.0.clone(), None))
                    .collect()
            }
        };
        Ok(StoragePage { entries })
    }

    async fn answer_runtime_api(
        &self,
        at: BlockRef,
        call: RuntimeCall,
    ) -> Result<Vec<u8>, ChainError> {
        let method = method::CALL;
        let _call = self.calls.begin(method, at.number).await?;
        self.check_hash(method, at)?;
        let spec = at.spec.state;
        match call.name.as_str() {
            METADATA_VERSIONS => {
                let (version, _) = self.metadata(spec)?;
                Ok(vec![version].encode())
            }
            METADATA_AT_VERSION => {
                let (version, bytes) = self.metadata(spec)?;
                if call.args != version.encode() {
                    return Err(ChainError::unexpected(format!(
                        "the metadata of spec {spec} is version {version}, and the call asked for 0x{}",
                        hex::encode(&call.args)
                    )));
                }
                self.served
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((at.number, spec));
                Ok(Some(bytes).encode())
            }
            name => self
                .fixture(method, at)?
                .calls
                .iter()
                .find(|c| c.name == name && c.args.0 == call.args)
                .map(|c| c.result.0.clone())
                .ok_or_else(|| {
                    ChainError::unexpected(format!(
                        "block {} has no recorded call {name}(0x{})",
                        at.number,
                        hex::encode(&call.args)
                    ))
                }),
        }
    }

    async fn answer_code_hash(&self, n: BlockNumber) -> Result<[u8; 32], ChainError> {
        let method = method::GET_STORAGE_HASH;
        let _call = self.calls.begin(method, n).await?;
        if self.specs.is_none() {
            return Err(ChainError::unexpected(format!(
                "fixtures record no runtime code hash, and block {n} asked for one"
            )));
        }
        let mut code = [0; 32];
        code[..4].copy_from_slice(&self.state_spec(method, n)?.get().to_le_bytes());
        Ok(code)
    }

    async fn answer_spec(&self, n: BlockNumber) -> Result<SpecVersion, ChainError> {
        let method = method::GET_RUNTIME_VERSION;
        let _call = self.calls.begin(method, n).await?;
        self.state_spec(method, n)
    }
}

impl BlockSource for FixtureSource {
    async fn finalized_head(&self, gate: &Gate) -> Result<BlockRef, ChainError> {
        let call = Call::head(method::GET_FINALIZED_HEAD);
        gate.send(call, self.answer_finalized_head()).await
    }

    async fn block_ref(&self, gate: &Gate, n: BlockNumber) -> Result<BlockRef, ChainError> {
        let call = Call::at(method::GET_BLOCK_HASH, n);
        gate.send(call, self.answer_block_ref(n)).await
    }

    async fn storage(
        &self,
        gate: &Gate,
        at: BlockRef,
        q: StorageQuery,
    ) -> Result<StoragePage, ChainError> {
        let call = Call::at(q.method(), at.number);
        gate.send(call, self.answer_storage(at, q)).await
    }

    async fn runtime_api(
        &self,
        gate: &Gate,
        at: BlockRef,
        call: RuntimeCall,
    ) -> Result<Vec<u8>, ChainError> {
        let request = Call::at(method::CALL, at.number);
        gate.send(request, self.answer_runtime_api(at, call)).await
    }

    async fn code_hash(&self, gate: &Gate, n: BlockNumber) -> Result<[u8; 32], ChainError> {
        let call = Call::at(method::GET_STORAGE_HASH, n);
        gate.send(call, self.answer_code_hash(n)).await
    }

    async fn spec(&self, gate: &Gate, n: BlockNumber) -> Result<SpecVersion, ChainError> {
        let call = Call::at(method::GET_RUNTIME_VERSION, n);
        gate.send(call, self.answer_spec(n)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RpcLimits;
    use crate::fixture::{Call, Hex, Prefix, Specs, create_parent};

    fn gate() -> Gate {
        Gate::new(RpcLimits::default(), "test")
    }

    /// The upgrade block of spec 490, which spec 488 executed.
    const U: BlockNumber = BlockNumber::new(9_478_217);
    const PRICE: &str = "SwapRuntimeApi_current_alpha_price";

    fn call(name: &str, args: &[u8]) -> RuntimeCall {
        RuntimeCall {
            name: name.to_owned(),
            args: args.to_vec(),
        }
    }

    fn entry(key: &[u8], value: Option<&[u8]>) -> Entry {
        Entry {
            key: Hex(key.to_vec()),
            value: value.map(|v| Hex(v.to_vec())),
        }
    }

    fn page(keys: &[u8]) -> Vec<Entry> {
        keys.iter().map(|&k| entry(&[9, k], Some(&[k]))).collect()
    }

    fn upgrade_block(block: BlockNumber) -> Fixture {
        Fixture {
            block: block.get(),
            hash: Hex([7; 32]),
            spec: Specs {
                executed_by: 488,
                state: 490,
            },
            storage: vec![entry(&[1], Some(&[10])), entry(&[2], None)],
            prefixes: vec![Prefix {
                prefix: Hex(vec![9]),
                pages: vec![page(&[1, 2]), page(&[3, 4]), page(&[5])],
            }],
            calls: vec![Call {
                name: PRICE.to_owned(),
                args: Hex(vec![1]),
                result: Hex(vec![42]),
            }],
        }
    }

    fn metadata_file(version: u8, spec: u8) -> Vec<u8> {
        [b"meta".as_slice(), &[version, spec]].concat()
    }

    fn source(blocks: &[BlockNumber]) -> FixtureSource {
        let metadata = HashMap::from([
            (SpecVersion::new(488), metadata_file(15, 88)),
            (SpecVersion::new(490), metadata_file(16, 90)),
        ]);
        FixtureSource::new(blocks.iter().map(|&n| upgrade_block(n)).collect(), metadata).unwrap()
    }

    fn unexpected(err: ChainError) -> String {
        match err {
            ChainError::Unexpected(text) => text,
            other => panic!("expected Unexpected, got {other:?}"),
        }
    }

    fn keys(page: StoragePage) -> Vec<Vec<u8>> {
        page.entries.into_iter().map(|(k, _)| k).collect()
    }

    #[tokio::test]
    async fn a_recorded_key_keeps_its_absent_value() {
        let s = source(&[U]);
        let at = s.block_ref(&gate(), U).await.unwrap();
        let page = s
            .storage(&gate(), at, StorageQuery::Keys(vec![vec![2], vec![1]]))
            .await
            .unwrap();
        assert_eq!(page.entries, [(vec![2], None), (vec![1], Some(vec![10]))]);
    }

    #[tokio::test]
    async fn what_the_fixture_lacks_is_an_error() {
        let gate = gate();
        let s = source(&[U]);
        let at = s.block_ref(&gate, U).await.unwrap();
        let key = s.storage(&gate, at, StorageQuery::Keys(vec![vec![1], vec![3]]));
        assert!(unexpected(key.await.unwrap_err()).contains("no recorded key 0x03"));
        let prefix = StorageQuery::Prefix {
            prefix: vec![8],
            start: None,
            page: 2,
        };
        let prefix = s.storage(&gate, at, prefix).await.unwrap_err();
        assert!(unexpected(prefix).contains("no recorded prefix 0x08"));
        let missing = s
            .runtime_api(&gate, at, call(PRICE, &[2]))
            .await
            .unwrap_err();
        assert!(unexpected(missing).contains("no recorded call"));
        assert_eq!(
            s.runtime_api(&gate, at, call(PRICE, &[1])).await.unwrap(),
            [42]
        );
        assert!(
            unexpected(s.code_hash(&gate, U).await.unwrap_err()).contains("no runtime code hash")
        );
    }

    #[tokio::test]
    async fn a_block_not_recorded_is_not_found() {
        let s = source(&[U]);
        let other = BlockNumber::new(U.get() + 1);
        let err = s.block_ref(&gate(), other).await.unwrap_err();
        assert!(matches!(err, ChainError::BlockNotFound { block, .. } if block == other));
        let at = BlockRef {
            number: other,
            ..s.block_ref(&gate(), U).await.unwrap()
        };
        let err = s
            .storage(&gate(), at, StorageQuery::Keys(vec![vec![1]]))
            .await;
        assert!(matches!(err, Err(ChainError::BlockNotFound { block, .. }) if block == other));
    }

    #[tokio::test]
    async fn a_read_with_the_right_number_and_the_wrong_hash_fails() {
        let gate = gate();
        let s = source(&[U]);
        let recorded = s.block_ref(&gate, U).await.unwrap();
        let wrong_hash = BlockRef {
            hash: BlockHash([8; 32]),
            ..recorded
        };

        let key = StorageQuery::Keys(vec![vec![1]]);
        let read = s.storage(&gate, wrong_hash, key.clone()).await.unwrap_err();
        let called = s.runtime_api(&gate, wrong_hash, call(PRICE, &[1])).await;
        let metadata = s.runtime_api(&gate, wrong_hash, call(METADATA_VERSIONS, &[]));

        let sent = "has the hash 0x0707070707070707070707070707070707070707070707070707070707070707, \
                    and the read sent 0x0808080808080808080808080808080808080808080808080808080808080808";
        assert_eq!(unexpected(read), format!("block {U} {sent}"));
        assert!(unexpected(called.unwrap_err()).contains(sent));
        assert!(unexpected(metadata.await.unwrap_err()).contains(sent));
        assert!(s.storage(&gate, recorded, key).await.is_ok());
    }

    #[tokio::test]
    async fn the_parent_of_a_recorded_block_runs_its_executing_spec() {
        let s = source(&[U]);
        let parent = U.prev().unwrap();
        let e = SpecVersion::new(488);
        assert_eq!(
            s.block_ref(&gate(), parent).await.unwrap(),
            BlockRef {
                number: parent,
                hash: BlockHash([0; 32]),
                spec: SpecAt {
                    executed_by: e,
                    state: e
                },
            }
        );
        assert_eq!(s.spec(&gate(), parent).await.unwrap(), e);
        assert_eq!(s.spec(&gate(), U).await.unwrap(), SpecVersion::new(490));
    }

    #[tokio::test]
    async fn finalized_head_is_the_highest_block() {
        let later = BlockNumber::new(U.get() + 10);
        let s = source(&[later, U]);
        assert_eq!(s.finalized_head(&gate()).await.unwrap().number, later);
    }

    #[tokio::test]
    async fn a_set_head_is_the_finalized_head_and_each_call_gives_its_block() {
        let later = BlockNumber::new(U.get() + 10);
        let s = source(&[later, U]);
        s.take_asked();

        s.set_head(U);
        let moved_back = s.finalized_head(&gate()).await.unwrap().number;
        s.block_ref(&gate(), later).await.unwrap();
        s.set_head(BlockNumber::new(1));
        let unrecorded = s.finalized_head(&gate()).await.unwrap_err();

        assert_eq!(moved_back, U);
        assert_eq!(s.take_asked(), [U, later]);
        assert_eq!(s.take_asked(), []);
        assert!(unexpected(unrecorded).contains("no fixture records the finalized head"));
    }

    #[tokio::test]
    async fn a_prefix_read_cuts_the_pages_again() {
        let gate = gate();
        let s = source(&[U]);
        let at = s.block_ref(&gate, U).await.unwrap();
        let read = |start: Option<&[u8]>| {
            s.storage(
                &gate,
                at,
                StorageQuery::Prefix {
                    prefix: vec![9],
                    start: start.map(<[u8]>::to_vec),
                    page: 3,
                },
            )
        };
        let first = read(None).await.unwrap();
        assert_eq!(keys(first), [[9, 1], [9, 2], [9, 3]]);
        let middle = read(Some(&[9, 2])).await.unwrap();
        assert_eq!(keys(middle), [[9, 3], [9, 4], [9, 5]]);
        let short = read(Some(&[9, 3])).await.unwrap();
        assert_eq!(short.entries, [(vec![9, 4], None), (vec![9, 5], None)]);
        let values = s
            .storage(&gate, at, StorageQuery::Keys(vec![vec![9, 4], vec![9, 5]]))
            .await
            .unwrap();
        assert_eq!(
            values.entries,
            [(vec![9, 4], Some(vec![4])), (vec![9, 5], Some(vec![5]))]
        );
        assert!(read(Some(&[9, 5])).await.unwrap().entries.is_empty());
    }

    #[tokio::test]
    async fn metadata_is_served_by_spec_and_noted() {
        let gate = gate();
        let s = source(&[U]);
        let parent = s.block_ref(&gate, U.prev().unwrap()).await.unwrap();
        let at = s.block_ref(&gate, U).await.unwrap();

        let versions = s
            .runtime_api(&gate, parent, call(METADATA_VERSIONS, &[]))
            .await;
        assert_eq!(versions.unwrap(), vec![15u32].encode());
        let md = s.runtime_api(&gate, parent, call(METADATA_AT_VERSION, &15u32.encode()));
        assert_eq!(md.await.unwrap(), Some(metadata_file(15, 88)).encode());

        let versions = s.runtime_api(&gate, at, call(METADATA_VERSIONS, &[])).await;
        assert_eq!(versions.unwrap(), vec![16u32].encode());
        let md = s.runtime_api(&gate, at, call(METADATA_AT_VERSION, &16u32.encode()));
        assert_eq!(md.await.unwrap(), Some(metadata_file(16, 90)).encode());
        let other = s.runtime_api(&gate, at, call(METADATA_AT_VERSION, &15u32.encode()));
        assert!(unexpected(other.await.unwrap_err()).contains("is version 16"));

        assert_eq!(
            s.served(),
            [
                (parent.number, SpecVersion::new(488)),
                (U, SpecVersion::new(490))
            ]
        );
    }

    #[tokio::test]
    async fn a_synthetic_block_holds_its_number_and_each_call_is_counted() {
        let last = BlockNumber::new(6);
        let s = FixtureSource::synthetic(BlockNumber::new(5)..=last);
        let key = FixtureSource::SYNTHETIC_KEY.to_vec();

        let at = s.block_ref(&gate(), last).await.unwrap();
        let page = s
            .storage(&gate(), at, StorageQuery::Keys(vec![key.clone()]))
            .await;

        assert_eq!(page.unwrap().entries, [(key, Some(6u32.encode()))]);
        assert_eq!(s.finalized_head(&gate()).await.unwrap(), at);
        assert_eq!((s.calls(), s.max_in_flight(), s.in_flight()), (3, 1, 0));
    }

    #[tokio::test]
    async fn a_dropped_call_is_no_longer_in_flight() {
        let hour = Duration::from_secs(3600);
        let s = FixtureSource::synthetic(U..=U).with_latency(hour..=hour);

        let cut = tokio::time::timeout(Duration::from_millis(1), s.block_ref(&gate(), U)).await;

        assert!(cut.is_err());
        assert_eq!((s.calls(), s.max_in_flight(), s.in_flight()), (1, 1, 0));
    }

    #[test]
    fn load_reads_only_the_named_cases() {
        let dir = std::env::temp_dir().join(format!("bt-chain-fixture-{}", std::process::id()));
        upgrade_block(U).save(&dir, "a").unwrap();
        upgrade_block(U).save(&dir, "b").unwrap();
        for (spec, file) in [(488, metadata_file(15, 88)), (490, metadata_file(16, 90))] {
            let path = metadata_path(&dir, SpecVersion::new(spec));
            create_parent(&path).unwrap();
            fs::write(path, file).unwrap();
        }

        let one = FixtureSource::load(&dir, &["a"]).map(|_| ());
        let both = FixtureSource::load(&dir, &["a", "b"]).map(|_| ());
        fs::remove_dir_all(&dir).unwrap();

        one.unwrap();
        assert!(matches!(both, Err(FixtureError::Collision(n)) if n == U.get()));
    }
}
