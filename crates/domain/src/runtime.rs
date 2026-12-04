//! A runtime the chain crate found and the store keeps.

use crate::{BlockNumber, SpecVersion};

/// One row of `runtime_version`: a spec, its upgrade block, and its metadata. The chain crate
/// cannot write the table, so it returns the row, and dropping it unused is a warning (D8).
#[must_use]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewRuntime {
    /// The spec version.
    pub spec: SpecVersion,
    /// The upgrade block, the first block whose state reports `spec`.
    pub first_block: BlockNumber,
    /// The `RuntimeMetadataPrefixed` bytes of `spec`.
    pub metadata: Vec<u8>,
}
