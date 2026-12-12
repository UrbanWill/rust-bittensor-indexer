//! A runtime whose metadata the store keeps.

use crate::{BlockNumber, SpecVersion};

/// One row of `runtime_version` that holds metadata: a spec, its upgrade block, and its metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredRuntime {
    /// The spec version.
    pub spec: SpecVersion,
    /// The upgrade block, the first block whose state reports `spec`.
    pub first_block: BlockNumber,
    /// The `RuntimeMetadataPrefixed` bytes of `spec`.
    pub metadata: Vec<u8>,
}
