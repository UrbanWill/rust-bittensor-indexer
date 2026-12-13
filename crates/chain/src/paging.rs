//! Reads many storage entries in requests of at most one page each.

use bt_domain::BlockRef;
use futures::future::try_join_all;
use std::num::NonZeroU32;
use subxt::Metadata;
use subxt::ext::frame_decode::storage::{
    IntoDecodableValues, IntoEncodableValues, decode_storage_key, decode_storage_key_values,
};
use subxt::ext::scale_decode::IntoVisitor;

use crate::decode::{decode_declared, storage_key};
use crate::items::SUBTENSOR;
use crate::{BlockSource, Chain, ChainError, DecodeError, Decodes, StoragePage, StorageQuery};

/// The default page size. The node rejects a `state_getKeysPaged` count above 1000.
pub(crate) const PAGE: NonZeroU32 = NonZeroU32::new(1000).unwrap();

/// Reads every key under `prefix` with its value, in the node's key order.
///
/// Only a page with no key ends the read. A node returns full pages until the map ends, and a
/// provider that caps a page below the size asked for returns short ones before that, so a short
/// page says nothing. Each page must start after the last key of the page before it. A page that
/// does not would repeat without end.
///
/// The keys of the next page are listed while the values of the page before are fetched, so a
/// read of `n` pages takes about `n + 2` round trips, not `2n + 1`. Every page is read at `at`.
pub(crate) async fn read_all_pages<S: BlockSource>(
    chain: &Chain<S>,
    at: BlockRef,
    prefix: Vec<u8>,
    page: NonZeroU32,
) -> Result<Vec<(Vec<u8>, Vec<u8>)>, ChainError> {
    let mut entries = Vec::new();
    let mut start: Option<Vec<u8>> = None;
    let mut listing = true;
    let mut listed: Vec<Vec<u8>> = Vec::new();
    while listing || !listed.is_empty() {
        let list = async {
            if !listing {
                return Ok(None);
            }
            let query = StorageQuery::Prefix {
                prefix: prefix.clone(),
                start: start.clone(),
                page: page.get(),
            };
            chain.storage(at, query).await.map(Some)
        };
        let keys = std::mem::take(&mut listed);
        let fetch = async {
            if keys.is_empty() {
                return Ok(None);
            }
            chain
                .storage(at, StorageQuery::Keys(keys.clone()))
                .await
                .map(Some)
        };
        let (next, values) = tokio::try_join!(list, fetch)?;

        if let Some(values) = values {
            let values = values.by_key();
            for key in keys {
                let value = values.get(at, "a paged map", &key)?.ok_or_else(|| {
                    ChainError::unexpected(format!(
                        "block {} lists key 0x{} with no value",
                        at.number,
                        hex::encode(&key)
                    ))
                })?;
                entries.push((key, value.to_vec()));
            }
        }
        let Some(next) = next else {
            continue;
        };
        let keys: Vec<Vec<u8>> = next.entries.into_iter().map(|(key, _)| key).collect();
        if let Some(start) = &start
            && let Some(early) = keys.iter().find(|key| *key <= start)
        {
            return Err(ChainError::unexpected(format!(
                "block {} lists key 0x{} in the page after key 0x{}",
                at.number,
                hex::encode(early),
                hex::encode(start)
            )));
        }
        match keys.last() {
            Some(last) => {
                start = Some(last.clone());
                listed = keys;
            }
            None => listing = false,
        }
    }
    Ok(entries)
}

/// Reads every entry of the map `SubtensorModule.entry` under the keys `under`, `()` for the
/// whole map, in the node's key order. Each entry is its decoded keys and its decoded value.
pub(crate) async fn read_map<S, P, K, V>(
    chain: &Chain<S>,
    at: BlockRef,
    md: &Metadata,
    entry: &'static str,
    under: P,
) -> Result<Vec<(K, V)>, ChainError>
where
    S: BlockSource,
    P: IntoEncodableValues,
    K: IntoDecodableValues,
    V: IntoVisitor,
{
    let prefix = storage_key(md, at, entry, under)?;
    let entries = read_all_pages(chain, at, prefix, chain.page).await?;
    Ok(decode_map(md, at, entry, &entries)?)
}

/// Decodes `entries` of the map `SubtensorModule.entry`, each a full storage key with its value,
/// into their keys and values, in the order given.
pub(crate) fn decode_map<K, V>(
    md: &Metadata,
    at: BlockRef,
    entry: &'static str,
    entries: &[(Vec<u8>, Vec<u8>)],
) -> Result<Vec<(K, V)>, DecodeError>
where
    K: IntoDecodableValues,
    V: IntoVisitor,
{
    entries
        .iter()
        .map(|(key, value)| {
            let parts = decode_storage_key(SUBTENSOR, entry, &mut &**key, md, md.types())
                .map_err(|e| DecodeError::state(at, Decodes::Storage, entry, e))?;
            let key = decode_storage_key_values::<K, _>(key, &parts, md.types())
                .map_err(|e| DecodeError::state(at, Decodes::Storage, entry, e))?;
            let value = decode_declared(md, at, SUBTENSOR, entry, Some(value))?;
            Ok((key, value))
        })
        .collect()
}

pub(crate) async fn read_keys<S: BlockSource>(
    chain: &Chain<S>,
    at: BlockRef,
    keys: Vec<Vec<u8>>,
    page: NonZeroU32,
) -> Result<StoragePage, ChainError> {
    let size = usize::try_from(page.get()).unwrap_or(usize::MAX);
    let reads = keys
        .chunks(size)
        .map(|chunk| chain.storage(at, StorageQuery::Keys(chunk.to_vec())));
    let entries = try_join_all(reads)
        .await?
        .into_iter()
        .flat_map(|read| read.entries)
        .collect();
    Ok(StoragePage { entries })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Gate, RpcLimits, RuntimeCall, SpecVersion};
    use bt_domain::{BlockHash, BlockNumber, SpecAt};
    use std::sync::Mutex;
    use tokio_util::sync::CancellationToken;

    const PREFIX: &[u8] = &[9];

    struct Map {
        len: u8,
        fail_after: Option<u8>,
        /// Whether a page holds its start key, where a node starts after it.
        from_start: bool,
        starts: Mutex<Vec<Option<Vec<u8>>>>,
    }

    impl Map {
        fn new(len: u8, fail_after: Option<u8>) -> Self {
            Self {
                len,
                fail_after,
                from_start: false,
                starts: Mutex::default(),
            }
        }

        fn key(i: u8) -> Vec<u8> {
            [PREFIX, &[i]].concat()
        }
    }

    impl BlockSource for Map {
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
            q: StorageQuery,
        ) -> Result<StoragePage, ChainError> {
            let (start, page) = match q {
                StorageQuery::Prefix { start, page, .. } => (start, page),
                StorageQuery::Keys(keys) => {
                    let entries = keys.into_iter().map(|key| (key, Some(vec![1]))).collect();
                    return Ok(StoragePage { entries });
                }
            };
            self.starts.lock().unwrap().push(start.clone());
            if let (Some(fail), Some(start)) = (self.fail_after, &start)
                && *start == Self::key(fail)
            {
                return Err(ChainError::unexpected("page failed"));
            }
            let entries = (0..self.len)
                .map(Self::key)
                .filter(|key| {
                    start
                        .as_ref()
                        .is_none_or(|start| key > start || (self.from_start && key == start))
                })
                .take(usize::try_from(page).unwrap_or(usize::MAX))
                .map(|key| (key, None))
                .collect();
            Ok(StoragePage { entries })
        }

        async fn runtime_api(
            &self,
            _: &Gate,
            _: BlockRef,
            _: RuntimeCall,
        ) -> Result<Vec<u8>, ChainError> {
            unimplemented!()
        }

        async fn code_hash(&self, _: &Gate, _: BlockNumber) -> Result<[u8; 32], ChainError> {
            unimplemented!()
        }

        async fn spec(&self, _: &Gate, _: BlockNumber) -> Result<SpecVersion, ChainError> {
            unimplemented!()
        }
    }

    fn at() -> BlockRef {
        BlockRef {
            number: BlockNumber::new(9_490_000),
            hash: BlockHash([0; 32]),
            spec: SpecAt {
                executed_by: SpecVersion::new(490),
                state: SpecVersion::new(490),
            },
        }
    }

    async fn read(map: Map) -> (Result<usize, ChainError>, Vec<Option<Vec<u8>>>) {
        let chain = Chain::new(map, RpcLimits::default(), CancellationToken::new());
        let read = read_all_pages(&chain, at(), PREFIX.to_vec(), NonZeroU32::new(3).unwrap()).await;
        let starts = chain.source().starts.lock().unwrap().clone();
        (read.map(|entries| entries.len()), starts)
    }

    #[tokio::test]
    async fn read_all_pages_asks_for_a_page_after_a_short_one() {
        let (read, starts) = read(Map::new(7, None)).await;
        assert_eq!(read.unwrap(), 7);
        assert_eq!(
            starts,
            [
                None,
                Some(Map::key(2)),
                Some(Map::key(5)),
                Some(Map::key(6))
            ],
            "four pages: 3, 3, 1, and then none"
        );
    }

    #[tokio::test]
    async fn read_all_pages_ends_on_the_empty_page_after_an_exact_multiple() {
        let (read, starts) = read(Map::new(6, None)).await;
        assert_eq!(read.unwrap(), 6);
        assert_eq!(starts, [None, Some(Map::key(2)), Some(Map::key(5))]);
    }

    #[tokio::test]
    async fn read_all_pages_of_an_empty_map_asks_once() {
        let (read, starts) = read(Map::new(0, None)).await;
        assert_eq!(read.unwrap(), 0);
        assert_eq!(starts, [None]);
    }

    /// A source that returns the start key again would otherwise be asked for the same page
    /// without end.
    #[tokio::test]
    async fn read_all_pages_fails_on_a_page_that_starts_at_its_start_key() {
        let map = Map {
            from_start: true,
            ..Map::new(7, None)
        };

        let (read, starts) = read(map).await;

        assert_eq!(
            read.unwrap_err().to_string(),
            "block 9490000 lists key 0x0902 in the page after key 0x0902"
        );
        assert_eq!(starts, [None, Some(Map::key(2))]);
    }

    #[tokio::test]
    async fn read_all_pages_fails_when_any_page_fails() {
        let (read, starts) = read(Map::new(7, Some(2))).await;
        assert!(read.is_err());
        assert_eq!(starts.len(), 2, "no page is read after the failed one");
    }
}
