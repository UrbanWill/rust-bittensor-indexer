//! Reads every entry under a storage key prefix, one page at a time.

use bt_domain::BlockRef;

use crate::{BlockSource, Chain, ChainError, StorageQuery};

/// The page size for every paged read. The node rejects a `state_getKeysPaged` count above 1000.
pub(crate) const PAGE: u32 = 1000;

/// Reads every key under `prefix` with its value, in the node's key order.
///
/// The pages run one after another, because each page starts after the previous page's last key.
/// The loop ends only on a short page, and an error on any page fails the read.
pub(crate) async fn read_all_pages<S: BlockSource>(
    chain: &Chain<S>,
    at: BlockRef,
    prefix: Vec<u8>,
    page: u32,
) -> Result<Vec<(Vec<u8>, Vec<u8>)>, ChainError> {
    let size = usize::try_from(page).unwrap_or(usize::MAX);
    let mut entries = Vec::new();
    let mut start = None;
    loop {
        let query = StorageQuery::Prefix {
            prefix: prefix.clone(),
            start,
            page,
        };
        let read = chain.storage(at, query).await?;
        let full = read.entries.len() >= size;
        start = read.entries.last().map(|(key, _)| key.clone());
        for (key, value) in read.entries {
            let value = value.ok_or_else(|| {
                ChainError::Unknown(Box::new(subxt::Error::other_str(
                    "the node listed a key under the prefix but holds no value for it",
                )))
            })?;
            entries.push((key, value));
        }
        if !full {
            return Ok(entries);
        }
    }
}
