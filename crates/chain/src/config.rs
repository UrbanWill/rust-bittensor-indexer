//! The subxt `Config` for events: which spec executed a block, and that spec's metadata (D6).

use bt_domain::BlockNumber;
use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};
use subxt::ArcMetadata;
use subxt::config::substrate::SubstrateExtrinsicParams;
use subxt::config::{Config, SubstrateConfig};

use crate::VersionTable;

/// Answers subxt's per-block hooks from a version table. Use it only for events, through
/// `OfflineClient`: its hook gives the spec that executed a block, while runtime API calls need
/// the spec in the block's own state. Clones share the registered metadata.
#[derive(Clone, Debug)]
pub struct Subtensor {
    table: Arc<RwLock<VersionTable>>,
    metadata: Arc<RwLock<HashMap<u32, ArcMetadata>>>,
}

impl Subtensor {
    /// Builds the hook over `table`, with no metadata registered. It reads the table at each
    /// block, so a spec added to the table later decodes the blocks it executed.
    pub fn new(table: Arc<RwLock<VersionTable>>) -> Subtensor {
        Subtensor {
            table,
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

    /// subxt reads the transaction version only to build transactions, which this config never
    /// does, so it is always 1.
    fn spec_and_transaction_version_for_block_number(&self, n: u64) -> Option<(u32, u32)> {
        let n = BlockNumber::new(u32::try_from(n).ok()?);
        let table = self.table.read().unwrap_or_else(PoisonError::into_inner);
        let spec = table.spec_at(n)?;
        Some((spec.executed_by.get(), 1))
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
