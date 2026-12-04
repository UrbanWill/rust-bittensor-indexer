//! The subxt `Config` for events: which spec executed a block, and that spec's metadata (D6).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, PoisonError, RwLock};
use subxt::ArcMetadata;
use subxt::config::substrate::SubstrateExtrinsicParams;
use subxt::config::{Config, SubstrateConfig};

use crate::VersionTable;

/// Answers subxt's per-block hooks from a version table. Use it only for events, through
/// `OfflineClient`: its hook gives the spec that executed a block, while runtime API calls need
/// the spec in the block's own state. Clones share both maps.
#[derive(Clone, Debug, Default)]
pub struct Subtensor {
    /// Upgrade block to the spec its state first reports.
    versions: Arc<RwLock<BTreeMap<u64, u32>>>,
    /// Each spec's metadata, registered through `set_metadata_for_spec_version`.
    metadata: Arc<RwLock<HashMap<u32, ArcMetadata>>>,
}

impl Subtensor {
    /// Builds the hook from `table`, with no metadata registered.
    pub fn new(table: &VersionTable) -> Subtensor {
        let versions = table
            .rows()
            .map(|(block, spec)| (u64::from(block), spec.get()))
            .collect();
        Subtensor {
            versions: Arc::new(RwLock::new(versions)),
            metadata: Arc::default(),
        }
    }
}

impl Config for Subtensor {
    type AccountId = <SubstrateConfig as Config>::AccountId;
    type Address = <SubstrateConfig as Config>::Address;
    type Signature = <SubstrateConfig as Config>::Signature;
    type Hasher = <SubstrateConfig as Config>::Hasher;
    type Header = <SubstrateConfig as Config>::Header;
    type TransactionExtensions = SubstrateExtrinsicParams<Self>;
    type AssetId = <SubstrateConfig as Config>::AssetId;

    /// Returns the spec that executed block `n`, the last one upgraded before `n`. The
    /// transaction version is never read offline, so it is always 1.
    fn spec_and_transaction_version_for_block_number(&self, n: u64) -> Option<(u32, u32)> {
        let versions = self.versions.read().unwrap_or_else(PoisonError::into_inner);
        versions.range(..n).next_back().map(|(_, &spec)| (spec, 1))
    }

    fn metadata_for_spec_version(&self, spec: u32) -> Option<ArcMetadata> {
        let metadata = self.metadata.read().unwrap_or_else(PoisonError::into_inner);
        metadata.get(&spec).cloned()
    }

    fn set_metadata_for_spec_version(&self, spec: u32, md: ArcMetadata) {
        let mut metadata = self
            .metadata
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        metadata.insert(spec, md);
    }
}
