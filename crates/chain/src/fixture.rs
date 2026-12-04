//! Recorded block state for offline tests: the file format, and the `Recorder` that writes it.
//!
//! A fixture holds the raw SCALE bytes one `Chain` read fetched at one block. It lives in
//! `<dir>/state/<case>.json`, and the metadata of each spec it needs in `<dir>/metadata/<spec>.scale`.

use bt_domain::{BlockNumber, BlockRef, SpecVersion};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use subxt::ext::codec::Decode;

use crate::runtimes::{METADATA_AT_VERSION, METADATA_VERSIONS};
use crate::{BlockSource, ChainError, RuntimeCall, StoragePage, StorageQuery};

/// One recorded block. Every list is sorted, so recording a block twice gives the same file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fixture {
    /// The block number.
    pub block: u32,
    /// The block hash.
    pub hash: Hex<[u8; 32]>,
    /// The block's two specs.
    pub spec: Specs,
    /// Every key read by `StorageQuery::Keys`, sorted by key.
    pub storage: Vec<Entry>,
    /// Every prefix read by `StorageQuery::Prefix`, sorted by prefix.
    pub prefixes: Vec<Prefix>,
    /// Every runtime API call except the metadata calls, sorted by name, then arguments.
    pub calls: Vec<Call>,
}

/// The two specs of a recorded block, as `SpecAt` holds them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Specs {
    /// The spec that executed the block.
    pub executed_by: u32,
    /// The spec the block's own state reports.
    pub state: u32,
}

/// A storage key with its raw value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// The full storage key.
    pub key: Hex<Vec<u8>>,
    /// The SCALE value, or `None` when the node holds no value for the key.
    pub value: Option<Hex<Vec<u8>>>,
}

/// The pages a paged read fetched under one prefix.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prefix {
    /// The key prefix.
    pub prefix: Hex<Vec<u8>>,
    /// Each page as the node returned it, in key order. Joined, they are every key under
    /// `prefix` up to where the read stopped, so a reader can cut them again at any page size.
    pub pages: Vec<Vec<Entry>>,
}

/// A runtime API call with its raw result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Call {
    /// The `{api}_{method}` name.
    pub name: String,
    /// The SCALE-encoded arguments.
    pub args: Hex<Vec<u8>>,
    /// The SCALE-encoded result.
    pub result: Hex<Vec<u8>>,
}

/// Bytes that read and write as a `0x`-prefixed hex string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hex<B>(pub B);

impl<B: AsRef<[u8]>> Serialize for Hex<B> {
    fn serialize<Z: Serializer>(&self, s: Z) -> Result<Z::Ok, Z::Error> {
        s.serialize_str(&format!("0x{}", hex::encode(&self.0)))
    }
}

impl<'de, B: TryFrom<Vec<u8>>> Deserialize<'de> for Hex<B> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let text = String::deserialize(d)?;
        let digits = text
            .strip_prefix("0x")
            .ok_or_else(|| D::Error::custom("hex without a 0x prefix"))?;
        let bytes = hex::decode(digits).map_err(D::Error::custom)?;
        let len = bytes.len();
        B::try_from(bytes)
            .map(Hex)
            .map_err(|_| D::Error::custom(format!("{len} bytes is the wrong length")))
    }
}

/// Errors from reading or writing fixture files.
#[derive(Debug, thiserror::Error)]
pub enum FixtureError {
    /// A fixture file could not be read or written.
    #[error("{}: {source}", path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// A fixture file is not valid fixture JSON.
    #[error("{}: {source}", path.display())]
    Json {
        /// The file.
        path: PathBuf,
        /// The cause, naming the field.
        source: serde_json::Error,
    },
}

impl Fixture {
    /// Writes the fixture to `<dir>/state/<case>.json`, replacing any file there, and returns the path.
    pub fn save(&self, dir: &Path, case: &str) -> Result<PathBuf, FixtureError> {
        let path = dir.join("state").join(format!("{case}.json"));
        let mut json = serde_json::to_string_pretty(self).map_err(|source| FixtureError::Json {
            path: path.clone(),
            source,
        })?;
        json.push('\n');
        create_parent(&path)?;
        fs::write(&path, json).map_err(|source| FixtureError::Io {
            path: path.clone(),
            source,
        })?;
        Ok(path)
    }
}

fn create_parent(path: &Path) -> Result<(), FixtureError> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    fs::create_dir_all(parent).map_err(|source| FixtureError::Io {
        path: parent.to_owned(),
        source,
    })
}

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
    /// Pages by prefix, then by start key. `None` is the first page and sorts first.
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

    /// Fails a request that a fixture of `self.block` could not answer.
    fn check_block(&self, at: BlockRef) -> Result<(), ChainError> {
        if at.number == self.block {
            return Ok(());
        }
        Err(ChainError::Unknown(Box::new(subxt::Error::other_str(
            format!(
                "the recorder keeps block {}, and the read asked for block {}",
                self.block, at.number
            ),
        ))))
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
            let path = dir.join("metadata").join(format!("{spec}.scale"));
            create_parent(&path)?;
            let io = |source| FixtureError::Io {
                path: path.clone(),
                source,
            };
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => file.write_all(&bytes).map_err(io)?,
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(io(e)),
            }
            written.push(path);
        }
        Ok(written)
    }
}

impl<S: BlockSource> BlockSource for Recorder<S> {
    async fn finalized_head(&self) -> Result<BlockRef, ChainError> {
        self.inner.finalized_head().await
    }

    async fn block_ref(&self, n: BlockNumber) -> Result<BlockRef, ChainError> {
        let at = self.inner.block_ref(n).await?;
        if n == self.block {
            self.kept().at = Some(at);
        }
        Ok(at)
    }

    async fn storage(&self, at: BlockRef, q: StorageQuery) -> Result<StoragePage, ChainError> {
        self.check_block(at)?;
        let page = self.inner.storage(at, q.clone()).await?;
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

    async fn runtime_api(&self, at: BlockRef, call: RuntimeCall) -> Result<Vec<u8>, ChainError> {
        let is_metadata = call.name == METADATA_VERSIONS || call.name == METADATA_AT_VERSION;
        if !is_metadata {
            self.check_block(at)?;
        }
        let result = self.inner.runtime_api(at, call.clone()).await?;
        if call.name == METADATA_AT_VERSION {
            // `Chain::metadata` fails on a result that does not decode, so there is nothing to keep.
            if let Ok(Some(prefixed)) = Option::<Vec<u8>>::decode(&mut result.as_slice()) {
                self.kept().metadata.insert(at.spec.state, prefixed);
            }
        } else if !is_metadata {
            self.kept()
                .calls
                .insert((call.name, call.args), result.clone());
        }
        Ok(result)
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
    use bt_domain::{BlockHash, SpecAt};
    use subxt::ext::codec::Encode;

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

    /// Answers every key with the key itself as its value, except key `[0]`, which has none.
    struct Echo;

    impl BlockSource for Echo {
        async fn finalized_head(&self) -> Result<BlockRef, ChainError> {
            Ok(at(N))
        }

        async fn block_ref(&self, n: BlockNumber) -> Result<BlockRef, ChainError> {
            Ok(at(n))
        }

        async fn storage(&self, _: BlockRef, q: StorageQuery) -> Result<StoragePage, ChainError> {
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

        async fn runtime_api(&self, _: BlockRef, call: RuntimeCall) -> Result<Vec<u8>, ChainError> {
            if call.name == METADATA_AT_VERSION {
                return Ok(Some(b"meta".to_vec()).encode());
            }
            Ok(call.args)
        }

        async fn code_hash(&self, _: BlockNumber) -> Result<[u8; 32], ChainError> {
            Ok([0; 32])
        }

        async fn spec(&self, _: BlockNumber) -> Result<SpecVersion, ChainError> {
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
        let at = r.block_ref(N).await.unwrap();
        r.storage(at, StorageQuery::Keys(vec![vec![3], vec![0], vec![1]]))
            .await
            .unwrap();
        let prefix = |start: Option<Vec<u8>>| StorageQuery::Prefix {
            prefix: vec![9],
            start,
            page: 2,
        };
        r.storage(at, prefix(Some(vec![9, 2]))).await.unwrap();
        r.storage(at, prefix(None)).await.unwrap();
        r.runtime_api(at, call("SwapRuntimeApi_current_alpha_price", &[2]))
            .await
            .unwrap();
        r.runtime_api(at, call("SwapRuntimeApi_current_alpha_price", &[1]))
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
        r.block_ref(N).await.unwrap();
        let parent = r.block_ref(BlockNumber::new(4_920_350)).await.unwrap();
        r.runtime_api(parent, call(METADATA_VERSIONS, &[]))
            .await
            .unwrap();
        r.runtime_api(parent, call(METADATA_AT_VERSION, &15u32.encode()))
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
            .storage(other, StorageQuery::Keys(vec![vec![1]]))
            .await
            .unwrap_err();
        assert!(matches!(err, ChainError::Unknown(_)));
    }

    #[test]
    fn unknown_field_is_rejected() {
        let text = r#"{"block":1,"hash":"0x0000000000000000000000000000000000000000000000000000000000000000",
            "spec":{"executed_by":1,"state":1},"storage":[],"prefixes":[],"calls":[],"extra":0}"#;
        let err = serde_json::from_str::<Fixture>(text).unwrap_err();
        assert!(err.to_string().contains("unknown field `extra`"), "{err}");
    }

    #[test]
    fn a_hash_of_the_wrong_length_is_rejected() {
        let text = r#"{"block":1,"hash":"0x00","spec":{"executed_by":1,"state":1},
            "storage":[],"prefixes":[],"calls":[]}"#;
        assert!(serde_json::from_str::<Fixture>(text).is_err());
    }
}
