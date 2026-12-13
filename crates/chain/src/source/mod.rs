//! Where `Chain` gets raw block data: a live node, or recorded bytes in tests.

use bt_domain::{BlockNumber, BlockRef, SpecVersion};
use std::collections::HashMap;
use std::future::Future;

use crate::{ChainError, DecodeError, Decodes, Gate};

mod classify;
mod connect;
pub(crate) mod method;
mod subxt;

pub use self::subxt::SubxtSource;
pub use connect::{ConnectError, connect};

/// Serves raw block data. `Chain` decodes what it returns.
///
/// Each method sends its node requests through `gate`, which `Chain` passes in. A source that
/// wraps another passes the gate on.
pub trait BlockSource: Send + Sync + 'static {
    /// Returns the finalized head with both of its specs.
    fn finalized_head(
        &self,
        gate: &Gate,
    ) -> impl Future<Output = Result<BlockRef, ChainError>> + Send;

    /// Returns block `n` with both of its specs.
    fn block_ref(
        &self,
        gate: &Gate,
        n: BlockNumber,
    ) -> impl Future<Output = Result<BlockRef, ChainError>> + Send;

    /// Reads raw storage at `at`.
    fn storage(
        &self,
        gate: &Gate,
        at: BlockRef,
        q: StorageQuery,
    ) -> impl Future<Output = Result<StoragePage, ChainError>> + Send;

    /// Calls a runtime API at `at` and returns the raw SCALE result.
    fn runtime_api(
        &self,
        gate: &Gate,
        at: BlockRef,
        call: RuntimeCall,
    ) -> impl Future<Output = Result<Vec<u8>, ChainError>> + Send;

    /// Returns the hash of the runtime code (`:code`) in the state of block `n`.
    fn code_hash(
        &self,
        gate: &Gate,
        n: BlockNumber,
    ) -> impl Future<Output = Result<[u8; 32], ChainError>> + Send;

    /// Returns the spec that the state of block `n` reports.
    fn spec(
        &self,
        gate: &Gate,
        n: BlockNumber,
    ) -> impl Future<Output = Result<SpecVersion, ChainError>> + Send;
}

/// The storage keys to read.
#[derive(Clone, Debug)]
pub enum StorageQuery {
    /// These exact keys.
    Keys(Vec<Vec<u8>>),
    /// One page of the keys under `prefix`, after `start`, with no value. A `Keys` read of them
    /// fetches their values.
    Prefix {
        /// The key prefix.
        prefix: Vec<u8>,
        /// The last key of the previous page, or `None` for the first page.
        start: Option<Vec<u8>>,
        /// The page size.
        page: u32,
    },
}

impl StorageQuery {
    /// The JSON-RPC method that serves the query.
    pub(crate) fn method(&self) -> &'static str {
        match self {
            StorageQuery::Keys(_) => method::QUERY_STORAGE_AT,
            StorageQuery::Prefix { .. } => method::GET_KEYS_PAGED,
        }
    }
}

/// Storage keys with their raw values.
#[derive(Clone, Debug, Default)]
pub struct StoragePage {
    /// Each key with its value. `None` means the node holds no value for the key.
    pub entries: Vec<(Vec<u8>, Option<Vec<u8>>)>,
}

impl StoragePage {
    /// The values of the page, to look up by storage key.
    pub(crate) fn by_key(&self) -> ByKey<'_> {
        let values = self
            .entries
            .iter()
            .map(|(key, value)| (key.as_slice(), value.as_deref()));
        ByKey(values.collect())
    }
}

/// The values of a storage answer by their storage key. A value belongs to the key it came
/// with, whatever its place in the answer.
pub(crate) struct ByKey<'a>(HashMap<&'a [u8], Option<&'a [u8]>>);

impl<'a> ByKey<'a> {
    /// The value of `key`, a storage key of `entry`. `None` when the node holds no value for the
    /// key. A key the answer does not hold is an error, never a key with no value.
    pub(crate) fn get(
        &self,
        at: BlockRef,
        entry: &'static str,
        key: &[u8],
    ) -> Result<Option<&'a [u8]>, DecodeError> {
        self.0.get(key).copied().ok_or_else(|| {
            DecodeError::state(
                at,
                Decodes::Storage,
                entry,
                format!("the answer holds no entry for key 0x{}", hex::encode(key)),
            )
        })
    }
}

/// A runtime API call, as subxt's `{trait}_{method}` name and SCALE-encoded arguments.
#[derive(Clone, Debug)]
pub struct RuntimeCall {
    /// The call name, such as `Metadata_metadata_at_version`.
    pub name: String,
    /// The SCALE-encoded arguments.
    pub args: Vec<u8>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_domain::{BlockHash, SpecAt};

    const AT: BlockNumber = BlockNumber::new(4_920_350);
    const SPEC: SpecVersion = SpecVersion::new(233);

    #[test]
    fn a_key_the_page_does_not_hold_fails_and_a_key_with_no_value_does_not() {
        let at = BlockRef {
            number: AT,
            hash: BlockHash([0; 32]),
            spec: SpecAt {
                executed_by: SPEC,
                state: SPEC,
            },
        };
        let page = StoragePage {
            entries: vec![(vec![1], None)],
        };
        let values = page.by_key();
        assert_eq!(values.get(at, "SubnetTAO", &[1]).unwrap(), None);
        let err = values.get(at, "SubnetAlphaIn", &[2]).unwrap_err();
        assert_eq!(err.item, "SubnetAlphaIn");
        assert_eq!(err.block, AT);
        assert_eq!(
            err.reason.to_string(),
            "the answer holds no entry for key 0x02"
        );
    }
}
