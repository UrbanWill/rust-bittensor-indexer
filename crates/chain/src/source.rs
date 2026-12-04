//! Where `Chain` gets raw block data: a live node, or recorded bytes in tests.

use bt_domain::{BlockHash, BlockNumber, BlockRef, SpecAt, SpecVersion};
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};
use subxt::config::substrate::H256;
use subxt::config::{Header, RpcConfigFor, SubstrateConfig};
use subxt::error::{
    BackendError, BlockError, EventsError, OfflineClientAtBlockError, OnlineClientAtBlockError,
    RpcError, RuntimeApiError, StorageError,
};
use subxt::rpcs::Error as RpcsError;
use subxt::rpcs::{LegacyRpcMethods, RpcClient, rpc_params};

use crate::{ChainError, DecodeError, DecodeKind, Decodes, VersionTable};

/// The storage key of the runtime code, `:code` in hex.
const CODE_KEY: &str = "0x3a636f6465";

/// Serves raw block data. `Chain` decodes what it returns.
pub trait BlockSource: Send + Sync + 'static {
    /// Returns the finalized head with both of its specs.
    fn finalized_head(&self) -> impl Future<Output = Result<BlockRef, ChainError>> + Send;

    /// Returns block `n` with both of its specs.
    fn block_ref(
        &self,
        n: BlockNumber,
    ) -> impl Future<Output = Result<BlockRef, ChainError>> + Send;

    /// Reads raw storage at `at`.
    fn storage(
        &self,
        at: BlockRef,
        q: StorageQuery,
    ) -> impl Future<Output = Result<StoragePage, ChainError>> + Send;

    /// Calls a runtime API at `at` and returns the raw SCALE result.
    fn runtime_api(
        &self,
        at: BlockRef,
        call: RuntimeCall,
    ) -> impl Future<Output = Result<Vec<u8>, ChainError>> + Send;

    /// Returns the hash of the runtime code (`:code`) in the state of block `n`.
    fn code_hash(
        &self,
        n: BlockNumber,
    ) -> impl Future<Output = Result<[u8; 32], ChainError>> + Send;

    /// Returns the spec that the state of block `n` reports.
    fn spec(&self, n: BlockNumber) -> impl Future<Output = Result<SpecVersion, ChainError>> + Send;
}

/// The storage keys to read.
#[derive(Clone, Debug)]
pub enum StorageQuery {
    /// These exact keys.
    Keys(Vec<Vec<u8>>),
    /// One page of the keys under `prefix`, after `start`.
    Prefix {
        /// The key prefix.
        prefix: Vec<u8>,
        /// The last key of the previous page, or `None` for the first page.
        start: Option<Vec<u8>>,
        /// The page size.
        page: u32,
    },
}

/// Storage keys with their raw values.
#[derive(Clone, Debug, Default)]
pub struct StoragePage {
    /// Each key with its value. `None` means the node holds no value for the key.
    pub entries: Vec<(Vec<u8>, Option<Vec<u8>>)>,
}

impl StoragePage {
    pub(crate) fn values(&self) -> Values<'_> {
        Values(self.entries.iter())
    }
}

pub(crate) struct Values<'a>(std::slice::Iter<'a, (Vec<u8>, Option<Vec<u8>>)>);

impl<'a> Values<'a> {
    pub(crate) fn next(
        &mut self,
        at: BlockRef,
        entry: &'static str,
    ) -> Result<Option<&'a [u8]>, DecodeError> {
        let (_, value) = self.0.next().ok_or_else(|| {
            DecodeError::state(
                at,
                Decodes::Storage,
                entry,
                "the node returned fewer values than keys",
            )
        })?;
        Ok(value.as_deref())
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

/// A `BlockSource` backed by one archive node.
pub struct SubxtSource {
    client: RpcClient,
    rpc: LegacyRpcMethods<RpcConfigFor<SubstrateConfig>>,
    specs: Option<Arc<RwLock<VersionTable>>>,
}

impl SubxtSource {
    /// Connects to a node over a secure WebSocket. Until `with_specs`, `block_ref` asks the node
    /// for both specs, which takes four requests a block.
    pub async fn connect(url: &str) -> Result<Self, ChainError> {
        let client = RpcClient::from_url(url)
            .await
            .map_err(|e| ChainError::Unknown(Box::new(e.into())))?;
        Ok(Self {
            rpc: LegacyRpcMethods::new(client.clone()),
            client,
            specs: None,
        })
    }

    /// Takes the specs of `block_ref` from `table` instead of asking the node, so a block costs one
    /// request. The caller keeps the table current: a block past a spec the table lacks gets the
    /// spec before it. A block the table cannot answer, at or before its base row, still asks the node.
    pub fn with_specs(self, table: Arc<RwLock<VersionTable>>) -> SubxtSource {
        SubxtSource {
            specs: Some(table),
            ..self
        }
    }

    async fn hash(&self, n: BlockNumber) -> Result<H256, ChainError> {
        classified("chain_getBlockHash", n, None, async {
            self.rpc
                .chain_get_block_hash(Some(u64::from(n).into()))
                .await
                .map_err(subxt::Error::from)
        })
        .await?
        .ok_or(ChainError::BlockNotFound(n))
    }

    /// Reads the block at `hash` with both of its specs. `known` is its number when the caller has one.
    async fn block_at_hash(
        &self,
        hash: H256,
        known: Option<BlockNumber>,
    ) -> Result<BlockRef, ChainError> {
        let at = known.unwrap_or(BlockNumber::new(0));
        let header = classified("chain_getHeader", at, None, async {
            self.rpc
                .chain_get_header(Some(hash))
                .await
                .map_err(subxt::Error::from)
        })
        .await?
        .ok_or_else(|| match known {
            Some(n) => ChainError::BlockNotFound(n),
            None => ChainError::other("header not found"),
        })?;
        let number = BlockNumber::try_from(header.number())
            .map_err(|_| ChainError::other("block number does not fit in u32"))?;

        Ok(BlockRef {
            number,
            hash: BlockHash(hash.0),
            spec: SpecAt {
                executed_by: self.spec_version(header.parent_hash, number).await?,
                state: self.spec_version(hash, number).await?,
            },
        })
    }

    /// Reads the spec in the state at `hash`. `block` names the block in an error.
    async fn spec_version(
        &self,
        hash: H256,
        block: BlockNumber,
    ) -> Result<SpecVersion, ChainError> {
        let version = classified("state_getRuntimeVersion", block, None, async {
            self.rpc
                .state_get_runtime_version(Some(hash))
                .await
                .map_err(subxt::Error::from)
        })
        .await?;
        Ok(SpecVersion::new(version.spec_version))
    }
}

impl BlockSource for SubxtSource {
    async fn finalized_head(&self) -> Result<BlockRef, ChainError> {
        let hash = classified("chain_getFinalizedHead", BlockNumber::new(0), None, async {
            self.rpc
                .chain_get_finalized_head()
                .await
                .map_err(subxt::Error::from)
        })
        .await?;

        self.block_at_hash(hash, None).await
    }

    async fn block_ref(&self, n: BlockNumber) -> Result<BlockRef, ChainError> {
        let hash = self.hash(n).await?;
        let spec = self.specs.as_ref().and_then(|table| {
            let table = table.read().unwrap_or_else(PoisonError::into_inner);
            table.spec_at(n)
        });
        match spec {
            Some(spec) => Ok(BlockRef {
                number: n,
                hash: BlockHash(hash.0),
                spec,
            }),
            None => self.block_at_hash(hash, Some(n)).await,
        }
    }

    async fn storage(&self, at: BlockRef, q: StorageQuery) -> Result<StoragePage, ChainError> {
        let hash = H256(at.hash.0);
        let spec = Some(at.spec.executed_by);
        let keys = match q {
            StorageQuery::Keys(keys) => keys,
            StorageQuery::Prefix {
                prefix,
                start,
                page,
            } => {
                classified("state_getKeysPaged", at.number, spec, async {
                    self.rpc
                        .state_get_keys_paged(&prefix, page, start.as_deref(), Some(hash))
                        .await
                        .map_err(subxt::Error::from)
                })
                .await?
            }
        };
        if keys.is_empty() {
            return Ok(StoragePage::default());
        }

        let sets = classified("state_queryStorageAt", at.number, spec, async {
            self.rpc
                .state_query_storage_at(keys.iter().map(Vec::as_slice), Some(hash))
                .await
                .map_err(subxt::Error::from)
        })
        .await?;

        let mut values: HashMap<Vec<u8>, Option<Vec<u8>>> = sets
            .into_iter()
            .flat_map(|set| set.changes)
            .map(|(k, v)| (k.0, v.map(|v| v.0)))
            .collect();

        let entries = keys
            .into_iter()
            .map(|k| {
                let v = values.remove(&k).flatten();
                (k, v)
            })
            .collect();
        Ok(StoragePage { entries })
    }

    async fn runtime_api(&self, at: BlockRef, call: RuntimeCall) -> Result<Vec<u8>, ChainError> {
        classified("state_call", at.number, Some(at.spec.state), async {
            self.rpc
                .state_call(&call.name, Some(&call.args), Some(H256(at.hash.0)))
                .await
                .map_err(subxt::Error::from)
        })
        .await
    }

    async fn code_hash(&self, n: BlockNumber) -> Result<[u8; 32], ChainError> {
        let hash = self.hash(n).await?;
        // `LegacyRpcMethods` has no `state_getStorageHash`.
        let code = classified("state_getStorageHash", n, None, async {
            self.client
                .request::<Option<H256>>("state_getStorageHash", rpc_params![CODE_KEY, hash])
                .await
                .map_err(subxt::Error::from)
        })
        .await?
        .ok_or_else(|| ChainError::other(format!("block {n} has no runtime code")))?;
        Ok(code.0)
    }

    async fn spec(&self, n: BlockNumber) -> Result<SpecVersion, ChainError> {
        let hash = self.hash(n).await?;
        self.spec_version(hash, n).await
    }
}

/// Runs one raw request and classifies its error. `spec` is `None` before the block's spec is known.
async fn classified<T>(
    method: &'static str,
    block: BlockNumber,
    spec: Option<SpecVersion>,
    request: impl Future<Output = Result<T, subxt::Error>>,
) -> Result<T, ChainError> {
    let started = Instant::now();
    request
        .await
        .map_err(|err| classify(err, method, block, spec, started.elapsed()))
}

/// Turns a `subxt::Error` into a `ChainError` variant. The only wildcard arm in the crate is here.
fn classify(
    err: subxt::Error,
    method: &'static str,
    block: BlockNumber,
    spec: Option<SpecVersion>,
    elapsed: Duration,
) -> ChainError {
    let decode = |err: subxt::Error| match spec {
        Some(spec) => ChainError::Decode(DecodeError {
            kind: DecodeKind::State,
            block,
            spec,
            item: method,
            reason: Box::new(err),
        }),
        None => ChainError::Unknown(Box::new(err)),
    };
    match rpc_error(&err) {
        Some(RpcsError::DisconnectedWillReconnect(_)) => {
            return ChainError::Disconnected(Box::new(err));
        }
        Some(e) if is_request_timeout(e) => {
            return ChainError::Timeout {
                method,
                block,
                after: elapsed,
            };
        }
        Some(RpcsError::User(u)) if RATE_LIMIT_CODES.contains(&u.code) => {
            return ChainError::RateLimited(Box::new(err));
        }
        Some(RpcsError::Decode(_) | RpcsError::Deserialization(_)) => return decode(err),
        _ => {}
    }
    if err.is_disconnected_will_reconnect() {
        return ChainError::Disconnected(Box::new(err));
    }
    match err {
        subxt::Error::OnlineClientAtBlockError(OnlineClientAtBlockError::BlockNotFound {
            ..
        }) => ChainError::BlockNotFound(block),
        subxt::Error::OfflineClientAtBlockError(OfflineClientAtBlockError::MetadataNotFound {
            spec_version,
        }) => ChainError::MetadataMissing(SpecVersion::new(spec_version)),
        subxt::Error::OtherCodecError(_)
        | subxt::Error::StorageValueError(_)
        | subxt::Error::ModuleErrorDecodeError(_)
        | subxt::Error::RuntimeApiError(RuntimeApiError::CouldNotDecodeResponse(_))
        | subxt::Error::StorageError(StorageError::NoValueFound) => decode(err),
        subxt::Error::EventsError(ref e) if !matches!(e, EventsError::CannotFetchEventBytes(_)) => {
            decode(err)
        }
        other => ChainError::Unknown(Box::new(other)),
    }
}

/// JSON-RPC codes that mean "slow down". The keyed node sends `-32029`. No node has sent `-32004`,
/// and no documentation names it, but mapping it costs nothing.
const RATE_LIMIT_CODES: [i32; 2] = [-32029, -32004];

/// The `subxt::rpcs::Error` inside a `subxt::Error`, wherever subxt nested it. The wrappers hold the
/// `BackendError` without `#[source]`, so `Error::source()` cannot reach it and each one is named here.
fn rpc_error(err: &subxt::Error) -> Option<&RpcsError> {
    let backend = match err {
        subxt::Error::OtherRpcClientError(e) => return Some(e),
        subxt::Error::BackendError(b) => b,
        subxt::Error::StorageError(
            StorageError::CannotFetchValue(b)
            | StorageError::CannotIterateValues(b)
            | StorageError::StreamFailure(b),
        ) => b,
        subxt::Error::RuntimeApiError(RuntimeApiError::CannotCallApi(b)) => b,
        subxt::Error::EventsError(EventsError::CannotFetchEventBytes(b)) => b,
        subxt::Error::BlockError(BlockError::CouldNotDownloadBlockHeader { reason, .. }) => reason,
        subxt::Error::OnlineClientAtBlockError(
            OnlineClientAtBlockError::CannotGetCurrentBlock { reason }
            | OnlineClientAtBlockError::CannotGetBlockHash { reason, .. }
            | OnlineClientAtBlockError::CannotGetBlockHeader { reason, .. }
            | OnlineClientAtBlockError::CannotGetSpecVersion { reason, .. },
        ) => reason,
        _ => return None,
    };
    match backend {
        BackendError::Rpc(RpcError::ClientError(e)) => Some(e),
        _ => None,
    }
}

/// The client's own request timeout. The plain client boxes jsonrpsee's `RequestTimeout` bare inside
/// `subxt::rpcs::Error::Client`.
fn is_request_timeout(err: &RpcsError) -> bool {
    use subxt::ext::jsonrpsee::core::client::Error as Jsonrpsee;
    let RpcsError::Client(inner) = err else {
        return false;
    };
    matches!(
        inner.downcast_ref::<Jsonrpsee>(),
        Some(Jsonrpsee::RequestTimeout)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_domain::Disposition;

    const AT: BlockNumber = BlockNumber::new(4_920_350);
    const SPEC: SpecVersion = SpecVersion::new(233);

    fn rpc(e: RpcsError) -> subxt::Error {
        subxt::Error::OtherRpcClientError(e)
    }

    #[test]
    fn a_page_with_fewer_values_than_keys_fails() {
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
        let mut values = page.values();
        assert_eq!(values.next(at, "SubnetTAO").unwrap(), None);
        let err = values.next(at, "SubnetAlphaIn").unwrap_err();
        assert_eq!(err.item, "SubnetAlphaIn");
        assert_eq!(err.block, AT);
    }

    #[test]
    fn classify_reconnect_is_disconnected() {
        let e = rpc(RpcsError::DisconnectedWillReconnect("x".into()));
        let c = classify(e, "m", AT, Some(SPEC), Duration::ZERO);
        assert!(matches!(c, ChainError::Disconnected(_)));
        assert_eq!(c.disposition(), Disposition::Retry);
    }

    #[test]
    fn classify_rate_limit_is_rate_limited() {
        for code in [-32029, -32004] {
            let u = subxt::rpcs::UserError {
                code,
                message: "Too Many Requests".into(),
                data: None,
            };
            let c = classify(rpc(RpcsError::User(u)), "m", AT, Some(SPEC), Duration::ZERO);
            assert!(matches!(c, ChainError::RateLimited(_)), "code {code}");
        }
    }

    #[test]
    fn classify_codec_is_decode() {
        let e = subxt::Error::OtherCodecError(subxt::ext::codec::Error::from("bad"));
        let c = classify(e, "state_call", AT, Some(SPEC), Duration::ZERO);
        assert!(matches!(
            c,
            ChainError::Decode(DecodeError {
                kind: DecodeKind::State,
                block: AT,
                spec: SPEC,
                item: "state_call",
                ..
            })
        ));
    }

    #[test]
    fn classify_codec_without_spec_is_unknown() {
        let e = subxt::Error::OtherCodecError(subxt::ext::codec::Error::from("bad"));
        let c = classify(e, "chain_getHeader", AT, None, Duration::ZERO);
        assert!(matches!(c, ChainError::Unknown(_)));
    }

    #[test]
    fn classify_client_request_timeout_is_timeout() {
        use subxt::ext::jsonrpsee::core::client::Error as Jsonrpsee;
        let e = rpc(RpcsError::Client(Box::new(Jsonrpsee::RequestTimeout)));
        let c = classify(e, "state_call", AT, Some(SPEC), Duration::from_secs(60));
        assert!(matches!(
            c,
            ChainError::Timeout { method: "state_call", block: AT, after, .. }
                if after == Duration::from_secs(60)
        ));
        assert_eq!(c.disposition(), Disposition::Retry);
    }
}
