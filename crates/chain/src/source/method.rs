//! The JSON-RPC methods a source sends, by the names the node knows them by.

pub(crate) const GET_FINALIZED_HEAD: &str = "chain_getFinalizedHead";
pub(crate) const GET_HEADER: &str = "chain_getHeader";
pub(crate) const GET_BLOCK_HASH: &str = "chain_getBlockHash";
pub(crate) const GET_RUNTIME_VERSION: &str = "state_getRuntimeVersion";
pub(crate) const GET_KEYS_PAGED: &str = "state_getKeysPaged";
pub(crate) const QUERY_STORAGE_AT: &str = "state_queryStorageAt";
pub(crate) const CALL: &str = "state_call";
pub(crate) const GET_STORAGE_HASH: &str = "state_getStorageHash";
