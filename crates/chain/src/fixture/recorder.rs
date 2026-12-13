//! The `Recorder`, which keeps what a live source returns for one block.

use bt_domain::{BlockNumber, BlockRef, SpecVersion};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use subxt::ext::codec::Decode;

use super::{Call, Entry, Fixture, FixtureError, Hex, Prefix, Specs};
use super::{metadata_path, write_atomically};
use crate::runtimes::{METADATA_AT_VERSION, METADATA_VERSIONS};
use crate::{BlockSource, ChainError, Gate, RuntimeCall, StoragePage, StorageQuery};

/// A `BlockSource` that passes each call to `inner` and keeps what block `block` returned.
///
/// Metadata calls are not kept as calls. Their `RuntimeMetadataPrefixed` bytes are kept by the
/// spec of the state they were fetched at, which is the spec they decode for.
pub struct Recorder<S: BlockSource> {
    inner: S,
    block: BlockNumber,
    kept: Mutex<Kept>,
}

type Page = Vec<(Vec<u8>, Option<Vec<u8>>)>;

#[derive(Default)]
struct Kept {
    at: Option<BlockRef>,
    storage: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    prefixes: BTreeMap<Vec<u8>, BTreeMap<Option<Vec<u8>>, Page>>,
    calls: BTreeMap<(String, Vec<u8>), Vec<u8>>,
    metadata: BTreeMap<SpecVersion, Vec<u8>>,
}

impl<S: BlockSource> Recorder<S> {
    /// Records the reads at `block` that pass through `inner`.
    pub fn new(inner: S, block: BlockNumber) -> Self {
        Self {
            inner,
            block,
            kept: Mutex::new(Kept::default()),
        }
    }

    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn check_block(&self, at: BlockRef) -> Result<(), ChainError> {
        if at.number == self.block {
            return Ok(());
        }
        Err(ChainError::unexpected(format!(
            "the recorder keeps block {}, and the read asked for block {}",
            self.block, at.number
        )))
    }

    /// Returns what was kept, or `None` before `block_ref` has returned the block.
    pub fn fixture(&self) -> Option<Fixture> {
        let kept = self.kept();
        let at = kept.at?;
        let entry = |(key, value): (&Vec<u8>, &Option<Vec<u8>>)| Entry {
            key: Hex(key.clone()),
            value: value.clone().map(Hex),
        };
        Some(Fixture {
            block: at.number.get(),
            hash: Hex(at.hash.0),
            spec: Specs {
                executed_by: at.spec.executed_by.get(),
                state: at.spec.state.get(),
            },
            storage: kept.storage.iter().map(entry).collect(),
            prefixes: kept
                .prefixes
                .iter()
                .map(|(prefix, pages)| Prefix {
                    prefix: Hex(prefix.clone()),
                    pages: pages
                        .values()
                        .map(|page| page.iter().map(|(k, v)| entry((k, v))).collect())
                        .collect(),
                })
                .collect(),
            calls: kept
                .calls
                .iter()
                .map(|((name, args), result)| Call {
                    name: name.clone(),
                    args: Hex(args.clone()),
                    result: Hex(result.clone()),
                })
                .collect(),
        })
    }

    /// Writes each kept metadata to `<dir>/metadata/<spec>.scale` unless that file exists, and
    /// returns the paths it wrote.
    pub fn save_metadata(&self, dir: &Path) -> Result<Vec<PathBuf>, FixtureError> {
        let metadata = self.kept().metadata.clone();
        let mut written = Vec::new();
        for (spec, bytes) in metadata {
            let path = metadata_path(dir, spec);
            if path.exists() {
                continue;
            }
            write_atomically(&path, &bytes)?;
            written.push(path);
        }
        Ok(written)
    }
}

impl<S: BlockSource> BlockSource for Recorder<S> {
    async fn finalized_head(&self, gate: &Gate) -> Result<BlockRef, ChainError> {
        self.inner.finalized_head(gate).await
    }

    async fn block_ref(&self, gate: &Gate, n: BlockNumber) -> Result<BlockRef, ChainError> {
        let at = self.inner.block_ref(gate, n).await?;
        if n == self.block {
            self.kept().at = Some(at);
        }
        Ok(at)
    }

    async fn storage(
        &self,
        gate: &Gate,
        at: BlockRef,
        q: StorageQuery,
    ) -> Result<StoragePage, ChainError> {
        self.check_block(at)?;
        let page = self.inner.storage(gate, at, q.clone()).await?;
        let mut kept = self.kept();
        match q {
            StorageQuery::Keys(_) => kept.storage.extend(page.entries.iter().cloned()),
            StorageQuery::Prefix { prefix, start, .. } => {
                kept.prefixes
                    .entry(prefix)
                    .or_default()
                    .insert(start, page.entries.clone());
            }
        }
        Ok(page)
    }

    async fn runtime_api(
        &self,
        gate: &Gate,
        at: BlockRef,
        call: RuntimeCall,
    ) -> Result<Vec<u8>, ChainError> {
        match call.name.as_str() {
            METADATA_VERSIONS => self.inner.runtime_api(gate, at, call).await,
            METADATA_AT_VERSION => {
                let result = self.inner.runtime_api(gate, at, call).await?;
                let prefixed = Option::<Vec<u8>>::decode(&mut result.as_slice())
                    .map_err(|e| ChainError::unexpected(format!("the metadata result: {e}")))?;
                if let Some(prefixed) = prefixed {
                    self.kept().metadata.insert(at.spec.state, prefixed);
                }
                Ok(result)
            }
            _ => {
                self.check_block(at)?;
                let result = self.inner.runtime_api(gate, at, call.clone()).await?;
                self.kept()
                    .calls
                    .insert((call.name, call.args), result.clone());
                Ok(result)
            }
        }
    }

    async fn code_hash(&self, gate: &Gate, n: BlockNumber) -> Result<[u8; 32], ChainError> {
        self.inner.code_hash(gate, n).await
    }

    async fn spec(&self, gate: &Gate, n: BlockNumber) -> Result<SpecVersion, ChainError> {
        self.inner.spec(gate, n).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RpcLimits;
    use bt_domain::{BlockHash, SpecAt};
    use subxt::ext::codec::Encode;

    fn gate() -> Gate {
        Gate::new(RpcLimits::default(), "test")
    }

    const N: BlockNumber = BlockNumber::new(4_920_351);

    fn at(number: BlockNumber) -> BlockRef {
        BlockRef {
            number,
            hash: BlockHash([7; 32]),
            spec: SpecAt {
                executed_by: SpecVersion::new(233),
                state: SpecVersion::new(233),
            },
        }
    }

    struct Echo;

    impl BlockSource for Echo {
        async fn finalized_head(&self, _: &Gate) -> Result<BlockRef, ChainError> {
            Ok(at(N))
        }

        async fn block_ref(&self, _: &Gate, n: BlockNumber) -> Result<BlockRef, ChainError> {
            Ok(at(n))
        }

        async fn storage(
            &self,
            _: &Gate,
            _: BlockRef,
            q: StorageQuery,
        ) -> Result<StoragePage, ChainError> {
            let keys = match q {
                StorageQuery::Keys(keys) => keys,
                StorageQuery::Prefix { prefix, start, .. } => {
                    let first = start.map_or(1, |s| s.last().copied().unwrap_or(0) + 1);
                    (first..first + 2)
                        .map(|b| [prefix.as_slice(), &[b]].concat())
                        .collect()
                }
            };
            let entries = keys
                .into_iter()
                .map(|k| {
                    let v = (k != [0]).then(|| k.clone());
                    (k, v)
                })
                .collect();
            Ok(StoragePage { entries })
        }

        async fn runtime_api(
            &self,
            _: &Gate,
            _: BlockRef,
            call: RuntimeCall,
        ) -> Result<Vec<u8>, ChainError> {
            if call.name == METADATA_AT_VERSION {
                return Ok(Some(b"meta".to_vec()).encode());
            }
            Ok(call.args)
        }

        async fn code_hash(&self, _: &Gate, _: BlockNumber) -> Result<[u8; 32], ChainError> {
            Ok([0; 32])
        }

        async fn spec(&self, _: &Gate, _: BlockNumber) -> Result<SpecVersion, ChainError> {
            Ok(SpecVersion::new(233))
        }
    }

    fn call(name: &str, args: &[u8]) -> RuntimeCall {
        RuntimeCall {
            name: name.to_owned(),
            args: args.to_vec(),
        }
    }

    async fn recorded() -> Recorder<Echo> {
        let r = Recorder::new(Echo, N);
        let at = r.block_ref(&gate(), N).await.unwrap();
        r.storage(
            &gate(),
            at,
            StorageQuery::Keys(vec![vec![3], vec![0], vec![1]]),
        )
        .await
        .unwrap();
        let prefix = |start: Option<Vec<u8>>| StorageQuery::Prefix {
            prefix: vec![9],
            start,
            page: 2,
        };
        r.storage(&gate(), at, prefix(Some(vec![9, 2])))
            .await
            .unwrap();
        r.storage(&gate(), at, prefix(None)).await.unwrap();
        r.runtime_api(
            &gate(),
            at,
            call("SwapRuntimeApi_current_alpha_price", &[2]),
        )
        .await
        .unwrap();
        r.runtime_api(
            &gate(),
            at,
            call("SwapRuntimeApi_current_alpha_price", &[1]),
        )
        .await
        .unwrap();
        r
    }

    fn json(fixture: &Fixture) -> String {
        serde_json::to_string(fixture).unwrap()
    }

    #[tokio::test]
    async fn recorder_sorts_what_it_keeps() {
        let fixture = recorded().await.fixture().unwrap();
        assert_eq!(
            json(&fixture),
            concat!(
                r#"{"block":4920351,"hash":"0x"#,
                "0707070707070707070707070707070707070707070707070707070707070707",
                r#"","spec":{"executed_by":233,"state":233},"#,
                r#""storage":[{"key":"0x00","value":null},{"key":"0x01","value":"0x01"},"#,
                r#"{"key":"0x03","value":"0x03"}],"#,
                r#""prefixes":[{"prefix":"0x09","pages":["#,
                r#"[{"key":"0x0901","value":"0x0901"},{"key":"0x0902","value":"0x0902"}],"#,
                r#"[{"key":"0x0903","value":"0x0903"},{"key":"0x0904","value":"0x0904"}]]}],"#,
                r#""calls":[{"name":"SwapRuntimeApi_current_alpha_price","args":"0x01","result":"0x01"},"#,
                r#"{"name":"SwapRuntimeApi_current_alpha_price","args":"0x02","result":"0x02"}]}"#,
            )
        );
    }

    #[tokio::test]
    async fn fixture_round_trips_through_json() {
        let fixture = recorded().await.fixture().unwrap();
        let back: Fixture = serde_json::from_str(&json(&fixture)).unwrap();
        assert_eq!(back, fixture);
    }

    #[tokio::test]
    async fn metadata_calls_are_not_kept_as_calls() {
        let r = Recorder::new(Echo, N);
        r.block_ref(&gate(), N).await.unwrap();
        let parent = r
            .block_ref(&gate(), BlockNumber::new(4_920_350))
            .await
            .unwrap();
        r.runtime_api(&gate(), parent, call(METADATA_VERSIONS, &[]))
            .await
            .unwrap();
        r.runtime_api(&gate(), parent, call(METADATA_AT_VERSION, &15u32.encode()))
            .await
            .unwrap();
        let fixture = r.fixture().unwrap();
        assert_eq!(fixture.block, 4_920_351);
        assert!(fixture.calls.is_empty());
    }

    #[tokio::test]
    async fn a_read_at_another_block_fails() {
        let r = Recorder::new(Echo, N);
        let other = at(BlockNumber::new(4_920_350));
        let err = r
            .storage(&gate(), other, StorageQuery::Keys(vec![vec![1]]))
            .await
            .unwrap_err();
        assert!(matches!(err, ChainError::Unexpected(_)));
    }
}
