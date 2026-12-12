//! Fetches and caches runtime metadata per spec.

use crate::RuntimeCall;
use crate::{BlockSource, Chain, ChainError, DecodeError, DecodeKind};
use bt_domain::{BlockRef, SpecVersion, StoredRuntime};
use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};
use subxt::ArcMetadata;
use subxt::Metadata;
use subxt::ext::codec::{Decode, Encode};
use tokio::sync::{Mutex, mpsc};

pub(crate) const METADATA_VERSIONS: &str = "Metadata_metadata_versions";
/// The runtime API call that returns one metadata version as `Option<RuntimeMetadataPrefixed bytes>`.
pub(crate) const METADATA_AT_VERSION: &str = "Metadata_metadata_at_version";

/// Decodes `RuntimeMetadataPrefixed` bytes, as `Chain::metadata_bytes` returns them.
pub fn decode_metadata(bytes: &[u8]) -> Result<Metadata, subxt::ext::codec::Error> {
    Metadata::decode(&mut &*bytes)
}

/// Metadata fetched so far, one entry per spec. Clones share the same cache.
#[derive(Clone, Default)]
pub struct Runtimes {
    /// Each spec's metadata, fetched once.
    metadata: Arc<RwLock<HashMap<SpecVersion, ArcMetadata>>>,
    /// Held across a fetch, so that reads which miss the same spec at once fetch it once.
    fetching: Arc<Mutex<()>>,
    /// Where each metadata fetched from the node goes, for the caller to store.
    fetched: Option<mpsc::UnboundedSender<FetchedMetadata>>,
}

/// The metadata of a spec as the node served it, which no earlier run had stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedMetadata {
    /// The spec version.
    pub spec: SpecVersion,
    /// The `RuntimeMetadataPrefixed` bytes of `spec`.
    pub metadata: Vec<u8>,
}

impl Runtimes {
    /// Decodes the metadata of each stored runtime, as `Store::runtimes` returns them.
    pub fn load(rows: Vec<StoredRuntime>) -> Result<Runtimes, ChainError> {
        let metadata = rows
            .into_iter()
            .map(|rt| {
                let md = decode_metadata(&rt.metadata).map_err(|e| DecodeError {
                    kind: DecodeKind::State,
                    block: rt.first_block,
                    spec: rt.spec,
                    item: "runtime_version.metadata",
                    reason: Box::new(e),
                })?;
                Ok((rt.spec, md.arc()))
            })
            .collect::<Result<_, ChainError>>()?;
        Ok(Runtimes {
            metadata: Arc::new(RwLock::new(metadata)),
            ..Runtimes::default()
        })
    }

    /// Sends each metadata that a read fetches from the node from now on to the returned
    /// receiver, once per spec. `chain` may not depend on `store`, so the caller stores them.
    pub fn report_fetched(self) -> (Runtimes, mpsc::UnboundedReceiver<FetchedMetadata>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let runtimes = Runtimes {
            fetched: Some(tx),
            ..self
        };

        (runtimes, rx)
    }

    pub(crate) fn get(&self, spec: SpecVersion) -> Option<ArcMetadata> {
        let cache = self.metadata.read().unwrap_or_else(PoisonError::into_inner);
        cache.get(&spec).cloned()
    }

    pub(crate) fn insert(&self, spec: SpecVersion, md: ArcMetadata) {
        let mut cache = self
            .metadata
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        cache.insert(spec, md);
    }
}

/// The kind of read the metadata is for, which picks the spec (D6).
#[derive(Clone, Copy)]
pub enum Decodes {
    /// Storage and events. Uses the spec that executed the block, fetched at block n−1.
    Storage,
    /// Runtime API calls. Uses the spec in the block's own state, fetched at block n.
    RuntimeApi,
}

impl Decodes {
    /// Returns the spec whose metadata a read of this kind at `at` decodes with.
    pub(crate) fn spec(self, at: BlockRef) -> SpecVersion {
        match self {
            Decodes::Storage => at.spec.executed_by,
            Decodes::RuntimeApi => at.spec.state,
        }
    }
}

impl<S: BlockSource> Chain<S> {
    /// Returns the metadata that a read of kind `of` at `at` decodes with, and the spec it belongs to.
    ///
    /// The metadata of a spec is fetched when a read first decodes with it, at the block that
    /// read is for: at `at` for a runtime API, and at its parent for storage. The node holds the
    /// state of both, because the read itself needs it.
    pub async fn metadata(
        &self,
        at: BlockRef,
        of: Decodes,
    ) -> Result<(SpecVersion, ArcMetadata), ChainError> {
        let spec = of.spec(at);

        if let Some(md) = self.runtimes.get(spec) {
            return Ok((spec, md));
        }
        let _fetching = self.runtimes.fetching.lock().await;
        if let Some(md) = self.runtimes.get(spec) {
            return Ok((spec, md));
        }

        let fetch_at = match of {
            Decodes::Storage => {
                let parent = at
                    .number
                    .prev()
                    .ok_or_else(|| ChainError::unexpected("block 0 has no parent"))?;
                self.block_ref(parent).await?
            }
            Decodes::RuntimeApi => at,
        };

        let (metadata, md) = self.fetch_metadata(fetch_at).await?;
        self.runtimes.insert(spec, md.clone());
        if let Some(fetched) = &self.runtimes.fetched {
            // A receiver that is gone stores nothing, and the next run fetches the spec again.
            let _ = fetched.send(FetchedMetadata { spec, metadata });
        }
        Ok((spec, md))
    }

    async fn fetch_metadata(&self, at: BlockRef) -> Result<(Vec<u8>, ArcMetadata), ChainError> {
        let bytes = self.metadata_bytes(at).await?;
        let md = decode_metadata(&bytes)
            .map_err(|e| DecodeError::state(at, Decodes::RuntimeApi, METADATA_AT_VERSION, e))?
            .arc();
        Ok((bytes, md))
    }

    /// Fetches the highest stable metadata version of the runtime in `at`'s state, through
    /// `runtime_api`, as `RuntimeMetadataPrefixed` bytes, which `Metadata::decode` reads.
    pub async fn metadata_bytes(&self, at: BlockRef) -> Result<Vec<u8>, ChainError> {
        let spec = at.spec.state;
        let fail = |item: &'static str, e: subxt::ext::codec::Error| {
            DecodeError::state(at, Decodes::RuntimeApi, item, e)
        };

        let versions = RuntimeCall {
            name: METADATA_VERSIONS.to_owned(),
            args: vec![],
        };
        let bytes = self.runtime_api(at, versions).await?;
        let version = Vec::<u32>::decode(&mut bytes.as_slice())
            .map_err(|e| fail(METADATA_VERSIONS, e))?
            .into_iter()
            .filter(|&v| v != u32::MAX)
            .max()
            .ok_or(ChainError::MetadataMissing(spec))?;

        let at_version = RuntimeCall {
            name: METADATA_AT_VERSION.to_owned(),
            args: version.encode(),
        };
        let bytes = self.runtime_api(at, at_version).await?;
        let opaque = Option::<Vec<u8>>::decode(&mut bytes.as_slice())
            .map_err(|e| fail(METADATA_AT_VERSION, e))?
            .ok_or(ChainError::MetadataMissing(spec))?;

        Ok(opaque)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RpcLimits, StoragePage, StorageQuery};
    use bt_domain::{BlockHash, BlockNumber, SpecAt};
    use std::sync::Mutex;
    use tokio_util::sync::CancellationToken;

    struct Versions {
        versions: Vec<u32>,
        asked: Mutex<Vec<Vec<u8>>>,
    }

    impl BlockSource for Versions {
        async fn finalized_head(&self) -> Result<BlockRef, ChainError> {
            unimplemented!()
        }

        async fn block_ref(&self, _: BlockNumber) -> Result<BlockRef, ChainError> {
            unimplemented!()
        }

        async fn storage(&self, _: BlockRef, _: StorageQuery) -> Result<StoragePage, ChainError> {
            unimplemented!()
        }

        async fn runtime_api(&self, _: BlockRef, call: RuntimeCall) -> Result<Vec<u8>, ChainError> {
            match call.name.as_str() {
                METADATA_VERSIONS => Ok(self.versions.encode()),
                METADATA_AT_VERSION => {
                    self.asked.lock().unwrap().push(call.args);
                    Ok(Some(vec![1_u8]).encode())
                }
                _ => unimplemented!(),
            }
        }

        async fn code_hash(&self, _: BlockNumber) -> Result<[u8; 32], ChainError> {
            unimplemented!()
        }

        async fn spec(&self, _: BlockNumber) -> Result<SpecVersion, ChainError> {
            unimplemented!()
        }
    }

    async fn asked_version(versions: &[u32]) -> Vec<u8> {
        let source = Versions {
            versions: versions.to_vec(),
            asked: Mutex::default(),
        };
        let chain = Chain::new(source, RpcLimits::default(), CancellationToken::new());
        let spec = SpecVersion::new(290);
        let at = BlockRef {
            number: BlockNumber::new(5_947_549),
            hash: BlockHash([0; 32]),
            spec: SpecAt {
                executed_by: spec,
                state: spec,
            },
        };
        chain.metadata_bytes(at).await.unwrap();
        let asked = chain.source().asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 1);
        asked.into_iter().next().unwrap()
    }

    #[tokio::test]
    async fn metadata_bytes_asks_for_the_highest_version_without_unstable() {
        assert_eq!(asked_version(&[14, 15]).await, 15_u32.encode());
        assert_eq!(
            asked_version(&[14, 15, u32::MAX]).await,
            15_u32.encode(),
            "specs 290 to 323 list 4294967295, the unstable version"
        );
        assert_eq!(asked_version(&[14, 15, 16]).await, 16_u32.encode());
    }
}
