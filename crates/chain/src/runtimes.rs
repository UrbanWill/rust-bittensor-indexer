//! Fetches and caches runtime metadata per spec.

use crate::RuntimeCall;
use crate::{BlockSource, Chain, ChainError, DecodeError};
use bt_domain::{BlockRef, SpecVersion};
use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};
use subxt::ArcMetadata;
use subxt::Metadata;
use subxt::ext::codec::{Decode, Encode};

/// The runtime API call that lists the metadata versions a runtime serves.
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
}

impl Runtimes {
    fn get(&self, spec: SpecVersion) -> Option<ArcMetadata> {
        let cache = self.metadata.read().unwrap_or_else(PoisonError::into_inner);
        cache.get(&spec).cloned()
    }

    fn insert(&self, spec: SpecVersion, md: ArcMetadata) {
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
    pub async fn metadata(
        &self,
        at: BlockRef,
        of: Decodes,
    ) -> Result<(SpecVersion, ArcMetadata), ChainError> {
        let spec = of.spec(at);

        if let Some(md) = self.runtimes.get(spec) {
            return Ok((spec, md));
        }

        let fetch_at = match of {
            Decodes::Storage => {
                let parent = at.number.prev().ok_or_else(|| {
                    ChainError::Unknown(Box::new(subxt::Error::other_str("block 0 has no parent")))
                })?;
                self.block_ref(parent).await?
            }
            Decodes::RuntimeApi => at,
        };

        let bytes = self.metadata_bytes(fetch_at).await?;
        let md = decode_metadata(&bytes)
            .map_err(|e| DecodeError::state(fetch_at, Decodes::RuntimeApi, METADATA_AT_VERSION, e))?
            .arc();
        self.runtimes.insert(spec, md.clone());
        Ok((spec, md))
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
