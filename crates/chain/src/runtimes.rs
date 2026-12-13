//! Fetches and caches runtime metadata per spec.

use crate::RuntimeCall;
use crate::{BlockSource, Chain, ChainError, DecodeError};
use bt_domain::{BlockRef, SpecVersion, StoredRuntime};
use futures::future::BoxFuture;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use subxt::ArcMetadata;
use subxt::Metadata;
use subxt::ext::codec::{Decode, Encode};
use tokio::sync::mpsc;

pub(crate) const METADATA_VERSIONS: &str = "Metadata_metadata_versions";
/// The runtime API call that returns one metadata version as `Option<RuntimeMetadataPrefixed bytes>`.
pub(crate) const METADATA_AT_VERSION: &str = "Metadata_metadata_at_version";

/// Decodes `RuntimeMetadataPrefixed` bytes, as `Chain::metadata_bytes` returns them.
pub fn decode_metadata(bytes: &[u8]) -> Result<Metadata, subxt::ext::codec::Error> {
    Metadata::decode(&mut &*bytes)
}

/// The spec that `md` declares in the `spec_version` of its `System` `Version` constant, which
/// is the runtime's `RuntimeVersion`, or `None` when it has no such constant.
fn declared_spec(md: &Metadata) -> Option<SpecVersion> {
    let version = md.pallet_by_name("System")?.constant_by_name("Version")?;
    let (_name, _impl_name, _authoring, spec) =
        <(String, String, u32, u32)>::decode(&mut version.value()).ok()?;
    Some(SpecVersion::new(spec))
}

/// The default of the decoded metadata a `Runtimes` keeps. A run decodes with the spec of its
/// newest blocks, and a backfill across an upgrade with one or two more.
pub(crate) const DEFAULT_DECODED: usize = 4;

/// Where a `Runtimes` finds the metadata of a spec that no read of this run has decoded yet.
pub trait MetadataStore: Send + Sync + 'static {
    /// The stored `RuntimeMetadataPrefixed` bytes of `spec`, or `None` when none are stored.
    fn stored_metadata(
        &self,
        spec: SpecVersion,
    ) -> BoxFuture<'_, Result<Option<Vec<u8>>, BoxError>>;
}

/// Why a `MetadataStore` gave no answer.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

impl MetadataStore for Vec<StoredRuntime> {
    fn stored_metadata(
        &self,
        spec: SpecVersion,
    ) -> BoxFuture<'_, Result<Option<Vec<u8>>, BoxError>> {
        let found = self
            .iter()
            .find(|rt| rt.spec == spec)
            .map(|rt| rt.metadata.clone());
        Box::pin(async move { Ok(found) })
    }
}

/// The metadata cache of a run. It decodes a spec's metadata when a read first needs it, from
/// the `MetadataStore` or else from the node, and keeps at most `capacity` decoded, dropping
/// the one used least recently. Clones share the same cache.
#[derive(Clone)]
pub struct Runtimes {
    /// Decoded metadata, the one used last at the end.
    decoded: Arc<Mutex<Vec<(SpecVersion, ArcMetadata)>>>,
    capacity: usize,
    /// How many metadata this cache has decoded, a spec decoded again after it was dropped
    /// included.
    decodes: Arc<AtomicU64>,
    stored: Option<Arc<dyn MetadataStore>>,
    /// One lock per spec, held across a fetch of that spec, so that reads which miss the same
    /// spec at once fetch it once, and a fetch that retries holds up no other spec.
    fetching: Arc<Mutex<HashMap<SpecVersion, Arc<tokio::sync::Mutex<()>>>>>,
    /// Where each metadata fetched from the node goes, for the caller to store.
    fetched: Option<mpsc::UnboundedSender<FetchedMetadata>>,
}

impl Default for Runtimes {
    /// An empty cache of `DEFAULT_DECODED` with no store, which fetches every spec from the node.
    fn default() -> Self {
        Runtimes {
            decoded: Arc::default(),
            capacity: DEFAULT_DECODED,
            decodes: Arc::default(),
            stored: None,
            fetching: Arc::default(),
            fetched: None,
        }
    }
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
    /// A cache that looks a spec up in `stored` before it asks the node. Nothing is decoded
    /// until a read needs it.
    pub fn from_stored(stored: impl MetadataStore) -> Runtimes {
        Runtimes {
            stored: Some(Arc::new(stored)),
            ..Runtimes::default()
        }
    }

    /// Keeps at most `capacity` decoded metadata, at least 1.
    pub fn with_capacity(self, capacity: usize) -> Runtimes {
        Runtimes {
            capacity: capacity.max(1),
            ..self
        }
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

    /// The specs whose metadata the cache holds decoded now, the one used last at the end.
    pub fn decoded(&self) -> Vec<SpecVersion> {
        let decoded = self.decoded.lock().unwrap_or_else(PoisonError::into_inner);
        decoded.iter().map(|(spec, _)| *spec).collect()
    }

    /// How many metadata the cache has decoded since it was made.
    pub fn decodes(&self) -> u64 {
        self.decodes.load(Ordering::Relaxed)
    }

    pub(crate) fn get(&self, spec: SpecVersion) -> Option<ArcMetadata> {
        let mut decoded = self.decoded.lock().unwrap_or_else(PoisonError::into_inner);
        let at = decoded.iter().position(|(held, _)| *held == spec)?;
        let used = decoded.remove(at);
        let md = used.1.clone();
        decoded.push(used);
        Some(md)
    }

    pub(crate) fn insert(&self, spec: SpecVersion, md: ArcMetadata) {
        let mut decoded = self.decoded.lock().unwrap_or_else(PoisonError::into_inner);
        decoded.retain(|(held, _)| *held != spec);
        if decoded.len() >= self.capacity {
            decoded.remove(0);
        }
        decoded.push((spec, md));
    }

    fn decode(&self, bytes: &[u8]) -> Result<ArcMetadata, subxt::ext::codec::Error> {
        let md = decode_metadata(bytes)?.arc();
        self.decodes.fetch_add(1, Ordering::Relaxed);
        Ok(md)
    }

    /// The lock that a fetch of `spec` holds.
    fn fetching(&self, spec: SpecVersion) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.fetching.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(locks.entry(spec).or_default())
    }

    /// The stored metadata of `spec`. A store that fails is logged, and the node is asked.
    async fn stored(&self, spec: SpecVersion) -> Option<Vec<u8>> {
        let stored = self.stored.as_ref()?;
        match stored.stored_metadata(spec).await {
            Ok(bytes) => bytes,
            Err(err) => {
                tracing::warn!(%spec, error = %err, "the stored metadata could not be read, so the node is asked");
                None
            }
        }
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
        let fetching = self.runtimes.fetching(spec);
        let _fetching = fetching.lock().await;
        if let Some(md) = self.runtimes.get(spec) {
            return Ok((spec, md));
        }
        if let Some(bytes) = self.runtimes.stored(spec).await {
            let md = self
                .runtimes
                .decode(&bytes)
                .map_err(|e| DecodeError::state(at, of, "runtime_version.metadata", e))?;
            let found = declared_spec(&md);
            if found != Some(spec) {
                return Err(ChainError::StoredMetadataMismatch {
                    expected: spec,
                    found,
                });
            }
            self.runtimes.insert(spec, md.clone());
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
        // The specs of `fetch_at` come from the spec table. A table that lacks an upgrade would
        // file the metadata of the new spec under the old one, here and in `runtime_version`.
        let found = self.spec(fetch_at.number).await?;
        if found != spec {
            return Err(ChainError::SpecMismatch {
                block: fetch_at.number,
                expected: spec,
                found,
            });
        }
        self.runtimes.insert(spec, md.clone());
        if let Some(fetched) = &self.runtimes.fetched {
            // A receiver that is gone stores nothing, and the next run fetches the spec again.
            let _ = fetched.send(FetchedMetadata { spec, metadata });
        }
        Ok((spec, md))
    }

    async fn fetch_metadata(&self, at: BlockRef) -> Result<(Vec<u8>, ArcMetadata), ChainError> {
        let bytes = self.metadata_bytes(at).await?;
        let md = self
            .runtimes
            .decode(&bytes)
            .map_err(|e| DecodeError::state(at, Decodes::RuntimeApi, METADATA_AT_VERSION, e))?;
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
    use crate::{Gate, RpcLimits, StoragePage, StorageQuery};
    use bt_domain::{BlockHash, BlockNumber, SpecAt};
    use std::sync::Mutex;
    use tokio_util::sync::CancellationToken;

    struct Versions {
        versions: Vec<u32>,
        asked: Mutex<Vec<Vec<u8>>>,
    }

    impl BlockSource for Versions {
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
            call: RuntimeCall,
        ) -> Result<Vec<u8>, ChainError> {
            match call.name.as_str() {
                METADATA_VERSIONS => Ok(self.versions.encode()),
                METADATA_AT_VERSION => {
                    self.asked.lock().unwrap().push(call.args);
                    Ok(Some(vec![1_u8]).encode())
                }
                _ => unimplemented!(),
            }
        }

        async fn code_hash(&self, _: &Gate, _: BlockNumber) -> Result<[u8; 32], ChainError> {
            unimplemented!()
        }

        async fn spec(&self, _: &Gate, _: BlockNumber) -> Result<SpecVersion, ChainError> {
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
