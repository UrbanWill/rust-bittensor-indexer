//! Where `Chain` gets raw block data: a live node, or recorded bytes in tests.

use bt_domain::{BlockHash, BlockNumber, BlockRef, SpecAt, SpecVersion};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};
use subxt::config::substrate::H256;
use subxt::config::{Header, RpcConfigFor, SubstrateConfig};
use subxt::error::{
    BackendError, BlockError, EventsError, OfflineClientAtBlockError, OnlineClientAtBlockError,
    RpcError, RuntimeApiError, StorageError,
};
use subxt::rpcs::Error as RpcsError;
use subxt::rpcs::client::ReconnectingRpcClient;
use subxt::rpcs::client::reconnecting_rpc_client::Error as ReconnectingError;
use subxt::rpcs::utils::url_is_secure;
use subxt::rpcs::{LegacyRpcMethods, RpcClient, UserError, rpc_params};
use tokio::time;

use crate::{Call, ChainError, DecodeError, DecodeKind, Decodes, VersionTable};

/// The storage key of the runtime code, `:code` in hex.
const CODE_KEY: &str = "0x3a636f6465";

/// Serves raw block data. `Chain` decodes what it returns.
pub trait BlockSource: Send + Sync + 'static {
    /// Whether the source passes each node request of a method through `send_request`, so that
    /// the rate cap, the permits, the timeout, and the metrics count requests. A source that does
    /// not is gated once per method call, as one request.
    const GATES_EACH_REQUEST: bool = false;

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

/// Why `connect` returned no client. The text names the URL by its place in `chain.urls` and
/// never holds the URL, because the URL carries the node's key.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// The node did not complete a connection in time.
    #[error("no answer from chain.urls[{index}] within {after:?}; a plain connect said: {plain}")]
    TimedOut {
        /// The place of the URL in `chain.urls`.
        index: usize,
        /// How long `connect` waited.
        after: Duration,
        /// What one attempt with a client that does not reconnect reported, such as a handshake
        /// the node rejected.
        plain: String,
    },
    /// No connection could be attempted.
    #[error("cannot connect to chain.urls[{index}]: {reason}")]
    Failed {
        /// The place of the URL in `chain.urls`.
        index: usize,
        /// What stopped the attempt, such as a URL that does not parse.
        reason: String,
    },
}

const CLIENT_TIMEOUT_MARGIN: Duration = Duration::from_secs(30);

const INSECURE_URL: &str = "the URL is neither wss nor https, and its host is not this machine";

const PLAIN_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

const REDACTED: &str = "<redacted>";

/// Connects to the node at `urls[index]` with a client that reconnects when its socket drops,
/// waits at most `rpc_timeout` for the first connection, and returns a source that reads
/// through it.
///
/// The client retries that one URL and never moves to another one. Its own request timeout is
/// set above `rpc_timeout`, which is the bound `Chain` puts on a call. An error text of the node
/// that the source keeps has the URL, its host, and its key redacted.
pub async fn connect(
    urls: &[String],
    index: usize,
    rpc_timeout: Duration,
) -> Result<SubxtSource, ConnectError> {
    let failed = |reason| ConnectError::Failed { index, reason };
    let url = urls
        .get(index)
        .ok_or_else(|| failed(format!("chain.urls holds {} URLs", urls.len())))?;
    // The reconnecting client connects to any URL. The URL carries the node's key, so it must
    // not travel in the clear.
    match url_is_secure(url) {
        Ok(true) => {}
        Ok(false) => return Err(failed(INSECURE_URL.to_owned())),
        Err(err) => return Err(failed(redact(&err.to_string(), url))),
    }

    let builder =
        ReconnectingRpcClient::builder().request_timeout(rpc_timeout + CLIENT_TIMEOUT_MARGIN);
    // Without the timeout a wrong URL would hang the start, because `build` retries the first
    // connection with no limit.
    match time::timeout(rpc_timeout, builder.build(url)).await {
        Ok(Ok(client)) => Ok(SubxtSource::new(RpcClient::new(client), url.clone())),
        Ok(Err(err)) => Err(failed(redact(&err.to_string(), url))),
        Err(_elapsed) => Err(ConnectError::TimedOut {
            index,
            after: rpc_timeout,
            plain: plain_connect(url, rpc_timeout.min(PLAIN_CONNECT_TIMEOUT)).await,
        }),
    }
}

/// That client reports a rejected handshake at once, where the reconnecting one keeps trying
/// and reports nothing.
async fn plain_connect(url: &str, timeout: Duration) -> String {
    match time::timeout(timeout, RpcClient::from_url(url)).await {
        Ok(Ok(_client)) => "it connected".to_owned(),
        Ok(Err(err)) => redact(&err.to_string(), url),
        Err(_elapsed) => format!("no answer within {timeout:?}"),
    }
}

/// A connect error can quote the URL whole, its host, or a redirect to a URL with the same key.
fn redact(text: &str, url: &str) -> String {
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let path_starts = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let (authority, path_and_query) = after_scheme.split_at(path_starts);
    let host_and_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match host_and_port.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => host_and_port,
    };

    let mut parts: Vec<&str> = path_and_query
        .split(['/', '?', '#', '&', '='])
        .chain([url, authority, host, host.trim_matches(['[', ']'])])
        .filter(|part| !part.is_empty())
        .collect();
    parts.sort_by_key(|part| Reverse(part.len()));
    parts
        .into_iter()
        .fold(text.to_owned(), |text, part| text.replace(part, REDACTED))
}

/// A `BlockSource` backed by one archive node.
///
/// It looks a block up by number only at or below the finalized head of the node's latest
/// answer, so the hash it returns is the finalized one (D43).
pub struct SubxtSource {
    client: RpcClient,
    url: String,
    rpc: LegacyRpcMethods<RpcConfigFor<SubstrateConfig>>,
    specs: Option<Arc<RwLock<VersionTable>>>,
    finalized: Mutex<Finalized>,
    last_head: Mutex<Option<LastHead>>,
}

/// The finalized head of the latest answer, so that a poll which finds the same hash needs no
/// other request. A hash names one block, so what was read for it stays true.
#[derive(Clone, Copy)]
struct LastHead {
    hash: H256,
    parent: H256,
    number: BlockNumber,
    spec: Option<SpecAt>,
}

/// The finalized heads the node has reported on this client.
#[derive(Clone, Copy, Default)]
struct Finalized {
    /// The highest one. A block at or below it exists.
    highest: Option<BlockNumber>,
    /// The one in the latest answer. It is lower than `highest` when the URL reaches a node
    /// that is behind the one that answered before.
    latest: Option<BlockNumber>,
}

impl SubxtSource {
    /// Reads through `client`, which is connected to `url`. Until `with_specs`, `block_ref` asks
    /// the node for both specs, which takes four requests a block.
    fn new(client: RpcClient, url: String) -> SubxtSource {
        SubxtSource {
            rpc: LegacyRpcMethods::new(client.clone()),
            client,
            url,
            specs: None,
            finalized: Mutex::default(),
            last_head: Mutex::default(),
        }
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

    fn finalized(&self) -> Finalized {
        *self
            .finalized
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn last_head(&self) -> Option<LastHead> {
        *self
            .last_head
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn set_last_head(&self, head: LastHead) {
        *self
            .last_head
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(head);
    }

    fn seen_head(&self) -> Option<BlockNumber> {
        self.finalized().highest
    }

    fn saw_head(&self, head: BlockNumber) {
        let mut seen = self
            .finalized
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        seen.highest = seen.highest.max(Some(head));
        seen.latest = Some(head);
    }

    /// Forgets the head of the latest answer. The client reconnects, possibly to another node
    /// behind the URL whose finalized head is lower, so the next block asks for the head again.
    /// `highest` stays, because a block at or below it exists.
    fn lost_connection(&self) {
        self.finalized
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .latest = None;
    }

    /// The error for a `null` answer of `method` where every block has a value: its hash, its
    /// header, or its runtime code.
    fn not_found(&self, method: &'static str, n: BlockNumber) -> ChainError {
        not_found(Call::at(method, n), self.seen_head())
    }

    /// Runs one raw request and classifies its error. `spec` is `None` before the block's spec
    /// is known.
    async fn classified<T>(
        &self,
        call: Call,
        spec: Option<SpecVersion>,
        request: impl Future<Output = Result<T, subxt::Error>>,
    ) -> Result<T, ChainError> {
        crate::send_request(call, async {
            let started = Instant::now();
            request.await.map_err(|err| {
                let head = self.seen_head();
                let class = classify(err, call, spec, head, started.elapsed());
                if let ChainError::Disconnected { .. } = class {
                    self.lost_connection();
                }
                redacted(class, &self.url)
            })
        })
        .await
    }

    /// Asks the node for its finalized head, and returns the head's hash, its parent's hash,
    /// and its number. `block` is the block the caller needs the head for, if any, and names
    /// it in an error.
    async fn read_head(
        &self,
        block: Option<BlockNumber>,
    ) -> Result<(H256, H256, BlockNumber), ChainError> {
        // Until the header is read the head has no number, so an unknown block here is the head.
        let head_not_found = |err| match err {
            ChainError::BlockNotFound { method, .. } | ChainError::BlockPastHead { method, .. } => {
                ChainError::HeadNotFound { method }
            }
            other => other,
        };
        let call = |method| Call { method, block };
        let hash = self
            .classified(call("chain_getFinalizedHead"), None, async {
                self.rpc
                    .chain_get_finalized_head()
                    .await
                    .map_err(subxt::Error::from)
            })
            .await
            .map_err(head_not_found)?;
        let known = self.last_head().filter(|last| last.hash == hash);
        let (parent, number) = match known {
            Some(last) => (last.parent, last.number),
            None => {
                let (parent, number) = self
                    .parent_and_number(hash, call("chain_getHeader"))
                    .await
                    .map_err(head_not_found)?
                    .ok_or(ChainError::HeadNotFound {
                        method: "chain_getHeader",
                    })?;
                self.set_last_head(LastHead {
                    hash,
                    parent,
                    number,
                    spec: None,
                });
                (parent, number)
            }
        };
        // The node reported this block as finalized, so from here on an answer that the block,
        // or one below it, is unknown is the answer of a node that lags, and is retried.
        self.saw_head(number);

        Ok((hash, parent, number))
    }

    /// Returns once the node's finalized head is at or past block `n`. The head of the latest
    /// answer decides, and the node is asked again only when that head is below `n`.
    ///
    /// The node answers `chain_getBlockHash` from its best chain, so above its finalized head
    /// it can return the hash of a block that is abandoned later.
    async fn finalized_at_or_past(&self, n: BlockNumber) -> Result<(), ChainError> {
        if self.finalized().latest.is_some_and(|head| n <= head) {
            return Ok(());
        }
        let (_, _, head) = self.read_head(Some(n)).await?;
        let method = GET_BLOCK_HASH;
        if n <= head {
            Ok(())
        } else if self.seen_head().is_some_and(|highest| n <= highest) {
            Err(ChainError::BlockNotFinalized { method, block: n })
        } else {
            Err(ChainError::BlockPastHead { method, block: n })
        }
    }

    /// Returns the hash of block `n`, which the node has finalized.
    async fn hash(&self, n: BlockNumber) -> Result<H256, ChainError> {
        self.finalized_at_or_past(n).await?;
        self.classified(Call::at(GET_BLOCK_HASH, n), None, async {
            self.rpc
                .chain_get_block_hash(Some(u64::from(n).into()))
                .await
                .map_err(subxt::Error::from)
        })
        .await?
        .ok_or_else(|| self.not_found(GET_BLOCK_HASH, n))
    }

    /// Reads the header at `hash` with `call`, and returns its parent's hash and its number, or
    /// `None` when the node has no such header.
    async fn parent_and_number(
        &self,
        hash: H256,
        call: Call,
    ) -> Result<Option<(H256, BlockNumber)>, ChainError> {
        let header = self
            .classified(call, None, async {
                self.rpc
                    .chain_get_header(Some(hash))
                    .await
                    .map_err(subxt::Error::from)
            })
            .await?;
        let Some(header) = header else {
            return Ok(None);
        };
        let number = BlockNumber::try_from(header.number()).map_err(|_| {
            ChainError::unexpected(format!("{call}: the block number does not fit in u32"))
        })?;

        Ok(Some((header.parent_hash, number)))
    }

    /// Reads both specs of block `number`, which has the hash `hash` and the parent `parent`.
    async fn spec_at(
        &self,
        hash: H256,
        parent: H256,
        number: BlockNumber,
    ) -> Result<SpecAt, ChainError> {
        Ok(SpecAt {
            executed_by: self.spec_version(parent, number).await?,
            state: self.spec_version(hash, number).await?,
        })
    }

    /// Reads the spec in the state at `hash`. `block` names the block in an error.
    async fn spec_version(
        &self,
        hash: H256,
        block: BlockNumber,
    ) -> Result<SpecVersion, ChainError> {
        let version = self
            .classified(Call::at("state_getRuntimeVersion", block), None, async {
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
    const GATES_EACH_REQUEST: bool = true;

    async fn finalized_head(&self) -> Result<BlockRef, ChainError> {
        let (hash, parent, number) = self.read_head(None).await?;
        let known = self
            .last_head()
            .filter(|last| last.hash == hash)
            .and_then(|last| last.spec);
        let spec = match known {
            Some(spec) => spec,
            None => {
                let spec = self.spec_at(hash, parent, number).await?;
                self.set_last_head(LastHead {
                    hash,
                    parent,
                    number,
                    spec: Some(spec),
                });
                spec
            }
        };

        Ok(BlockRef {
            number,
            hash: BlockHash(hash.0),
            spec,
        })
    }

    async fn block_ref(&self, n: BlockNumber) -> Result<BlockRef, ChainError> {
        let hash = self.hash(n).await?;
        let spec = self.specs.as_ref().and_then(|table| {
            let table = table.read().unwrap_or_else(PoisonError::into_inner);
            table.spec_at(n)
        });
        if let Some(spec) = spec {
            return Ok(BlockRef {
                number: n,
                hash: BlockHash(hash.0),
                spec,
            });
        }
        let (parent, number) = self
            .parent_and_number(hash, Call::at("chain_getHeader", n))
            .await?
            .ok_or_else(|| self.not_found("chain_getHeader", n))?;

        Ok(BlockRef {
            number,
            hash: BlockHash(hash.0),
            spec: self.spec_at(hash, parent, number).await?,
        })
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
                let keys = self
                    .classified(Call::at("state_getKeysPaged", at.number), spec, async {
                        self.rpc
                            .state_get_keys_paged(&prefix, page, start.as_deref(), Some(hash))
                            .await
                            .map_err(subxt::Error::from)
                    })
                    .await?;
                let entries = keys.into_iter().map(|key| (key, None)).collect();
                return Ok(StoragePage { entries });
            }
        };
        if keys.is_empty() {
            return Ok(StoragePage::default());
        }

        let sets = self
            .classified(Call::at(QUERY_STORAGE_AT, at.number), spec, async {
                self.rpc
                    .state_query_storage_at(keys.iter().map(Vec::as_slice), Some(hash))
                    .await
                    .map_err(subxt::Error::from)
            })
            .await?;

        let answered: HashMap<Vec<u8>, Option<Vec<u8>>> = sets
            .into_iter()
            .flat_map(|set| set.changes)
            .map(|(k, v)| (k.0, v.map(|v| v.0)))
            .collect();
        // A node answers each key, with `null` for one that has no value. A key the answer
        // leaves out must not read as that `null`, which decodes as the item's default.
        let asked: HashSet<&[u8]> = keys.iter().map(Vec::as_slice).collect();
        let missing = asked
            .iter()
            .filter(|key| !answered.contains_key(**key))
            .count();
        let unasked = answered
            .keys()
            .filter(|key| !asked.contains(key.as_slice()))
            .count();
        if missing > 0 || unasked > 0 {
            return Err(ChainError::StorageKeysMismatch {
                method: QUERY_STORAGE_AT,
                block: at.number,
                asked: asked.len(),
                missing,
                unasked,
            });
        }

        let entries = keys
            .into_iter()
            .map(|key| {
                let value = answered.get(&key).cloned().flatten();
                (key, value)
            })
            .collect();
        Ok(StoragePage { entries })
    }

    async fn runtime_api(&self, at: BlockRef, call: RuntimeCall) -> Result<Vec<u8>, ChainError> {
        let call_at = Call::at("state_call", at.number);
        self.classified(call_at, Some(at.spec.state), async {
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
        let code = self
            .classified(Call::at(GET_STORAGE_HASH, n), None, async {
                self.client
                    .request::<Option<H256>>(GET_STORAGE_HASH, rpc_params![CODE_KEY, hash])
                    .await
                    .map_err(subxt::Error::from)
            })
            .await?
            .ok_or_else(|| self.not_found(GET_STORAGE_HASH, n))?;
        Ok(code.0)
    }

    async fn spec(&self, n: BlockNumber) -> Result<SpecVersion, ChainError> {
        let hash = self.hash(n).await?;
        self.spec_version(hash, n).await
    }
}

/// The method of the request that looks a block's hash up by its number.
const GET_BLOCK_HASH: &str = "chain_getBlockHash";

/// The method of the request that reads the values of storage keys.
const QUERY_STORAGE_AT: &str = "state_queryStorageAt";

/// The method of the request that reads the hash of the runtime code.
const GET_STORAGE_HASH: &str = "state_getStorageHash";

/// The error for a block the node does not know, as the answer to `call`. A block at or below
/// `head`, the highest finalized head the node has reported, exists, so the node lags and a
/// retry can find it. Nothing says that any other block exists. A call for the finalized head
/// has no block, and the head it asked for is the one the node does not know.
fn not_found(call: Call, head: Option<BlockNumber>) -> ChainError {
    let method = call.method;
    match call.block {
        None => ChainError::HeadNotFound { method },
        Some(block) if head.is_some_and(|head| block <= head) => {
            ChainError::BlockNotFound { method, block }
        }
        Some(block) => ChainError::BlockPastHead { method, block },
    }
}

/// Redacts `url` from the node's text that `err` keeps.
fn redacted(err: ChainError, url: &str) -> ChainError {
    match err {
        ChainError::ServerError {
            call,
            code,
            message,
        } => ChainError::ServerError {
            call,
            code,
            message: redact(&message, url),
        },
        ChainError::Unknown {
            call,
            code,
            message,
        } => ChainError::Unknown {
            call,
            code,
            message: redact(&message, url),
        },
        other => other,
    }
}

/// Turns a `subxt::Error` into a `ChainError` variant. `head` is the highest finalized head the
/// node has reported. The only wildcard arm in the crate is here.
fn classify(
    err: subxt::Error,
    call: Call,
    spec: Option<SpecVersion>,
    head: Option<BlockNumber>,
    elapsed: Duration,
) -> ChainError {
    let unknown = |err: &subxt::Error, code| ChainError::Unknown {
        call,
        code,
        message: err.to_string(),
    };
    let decode = |err: subxt::Error| match (spec, call.block) {
        (Some(spec), Some(block)) => ChainError::Decode(DecodeError {
            kind: DecodeKind::State,
            block,
            spec,
            item: call.method,
            reason: Box::new(err),
        }),
        _ => unknown(&err, None),
    };
    let mut code = None;
    match rpc_error(&err) {
        Some(RpcsError::DisconnectedWillReconnect(_)) => {
            return ChainError::Disconnected {
                call,
                source: Box::new(err),
            };
        }
        Some(e) if is_request_timeout(e) => {
            return ChainError::Timeout {
                call,
                after: elapsed,
            };
        }
        Some(RpcsError::User(answer)) => {
            code = Some(answer.code);
            match (NodeAnswer::of(answer), call.block) {
                (Some(NodeAnswer::RateLimited), _) => {
                    return ChainError::RateLimited {
                        call,
                        code: answer.code,
                    };
                }
                (Some(NodeAnswer::StatePruned), Some(block)) => {
                    return ChainError::StatePruned {
                        method: call.method,
                        block,
                        code: answer.code,
                    };
                }
                (Some(NodeAnswer::UnknownBlock), _) => return not_found(call, head),
                (Some(NodeAnswer::ServerError), _) => {
                    return ChainError::ServerError {
                        call,
                        code: answer.code,
                        message: answer.message.clone(),
                    };
                }
                (Some(NodeAnswer::StatePruned) | None, _) => {}
            }
        }
        Some(RpcsError::Decode(_) | RpcsError::Deserialization(_)) => return decode(err),
        _ => {}
    }
    if err.is_disconnected_will_reconnect() {
        return ChainError::Disconnected {
            call,
            source: Box::new(err),
        };
    }
    match err {
        subxt::Error::OnlineClientAtBlockError(OnlineClientAtBlockError::BlockNotFound {
            ..
        }) => not_found(call, head),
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
        other => unknown(&other, code),
    }
}

/// What a JSON-RPC error answer of the node means.
enum NodeAnswer {
    RateLimited,
    StatePruned,
    UnknownBlock,
    ServerError,
}

impl NodeAnswer {
    /// Reads an answer by its code and its message. The node sends a pruned state and an unknown
    /// block under one code, 4003 or 4001 by method, and a failing runtime API under 4003 too, so
    /// only the message tells them apart. The message is matched under any code, because a
    /// gateway in front of the node can pass the text on under a code of its own.
    fn of(answer: &UserError) -> Option<NodeAnswer> {
        let message = answer.message.to_ascii_lowercase();
        if RATE_LIMIT_CODES.contains(&answer.code) {
            Some(NodeAnswer::RateLimited)
        } else if message.contains(STATE_PRUNED) {
            Some(NodeAnswer::StatePruned)
        } else if UNKNOWN_BLOCK.iter().any(|text| message.contains(text)) {
            Some(NodeAnswer::UnknownBlock)
        } else if SERVER_ERROR_CODES.contains(&answer.code) {
            Some(NodeAnswer::ServerError)
        } else {
            None
        }
    }
}

/// What a node that prunes state says about a block whose state is gone, in lower case.
const STATE_PRUNED: &str = "state already discarded";

/// What a node says about a block it does not have, in lower case: `UnknownBlock: ...` from the
/// client, and `Api called for an unknown Block: ...` from the runtime API.
const UNKNOWN_BLOCK: [&str; 2] = ["unknownblock", "unknown block"];

/// JSON-RPC codes for a failure on the node's side: `-32603` is "Internal error", and `-32000`
/// is the first of the codes the specification leaves to the server.
const SERVER_ERROR_CODES: [i32; 2] = [-32603, -32000];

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

/// The client's own request timeout. The reconnecting client boxes jsonrpsee's `RequestTimeout`
/// inside its own `Error::RpcError`, and the plain client boxes it bare, both inside
/// `subxt::rpcs::Error::Client`.
fn is_request_timeout(err: &RpcsError) -> bool {
    use subxt::ext::jsonrpsee::core::client::Error as Jsonrpsee;
    let RpcsError::Client(inner) = err else {
        return false;
    };
    matches!(
        inner.downcast_ref::<ReconnectingError>(),
        Some(ReconnectingError::RpcError(Jsonrpsee::RequestTimeout))
    ) || matches!(
        inner.downcast_ref::<Jsonrpsee>(),
        Some(Jsonrpsee::RequestTimeout)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_domain::{Disposition, HasDisposition};

    const AT: BlockNumber = BlockNumber::new(4_920_350);
    const SPEC: SpecVersion = SpecVersion::new(233);

    fn rpc(e: RpcsError) -> subxt::Error {
        subxt::Error::OtherRpcClientError(e)
    }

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

    #[test]
    fn classify_reconnect_is_disconnected() {
        let e = rpc(RpcsError::DisconnectedWillReconnect("x".into()));
        let c = classify(e, Call::at("m", AT), Some(SPEC), None, Duration::ZERO);
        assert!(matches!(c, ChainError::Disconnected { .. }));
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
            let c = classify(
                rpc(RpcsError::User(u)),
                Call::at("m", AT),
                Some(SPEC),
                None,
                Duration::ZERO,
            );
            assert!(
                matches!(c, ChainError::RateLimited { code: c, .. } if c == code),
                "code {code}"
            );
        }
    }

    #[test]
    fn classify_codec_is_decode() {
        let e = subxt::Error::OtherCodecError(subxt::ext::codec::Error::from("bad"));
        let c = classify(
            e,
            Call::at("state_call", AT),
            Some(SPEC),
            None,
            Duration::ZERO,
        );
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
        let c = classify(
            e,
            Call::at("chain_getHeader", AT),
            None,
            None,
            Duration::ZERO,
        );
        assert!(matches!(c, ChainError::Unknown { code: None, .. }));
    }

    #[test]
    fn classify_client_request_timeout_is_timeout() {
        use subxt::ext::jsonrpsee::core::client::Error as Jsonrpsee;
        let reconnecting = ReconnectingError::RpcError(Jsonrpsee::RequestTimeout);
        let shapes: [Box<dyn std::error::Error + Send + Sync>; 2] =
            [Box::new(reconnecting), Box::new(Jsonrpsee::RequestTimeout)];

        for shape in shapes {
            let e = rpc(RpcsError::Client(shape));
            let c = classify(
                e,
                Call::at("state_call", AT),
                Some(SPEC),
                None,
                Duration::from_secs(60),
            );
            assert_eq!(
                c.to_string(),
                "state_call at block 4920350 timed out after 60s"
            );
            assert_eq!(c.disposition(), Disposition::Retry);
        }
    }

    #[tokio::test]
    async fn connect_times_out_names_the_url_index() {
        // Nothing accepts on the listener, so the system completes each TCP connection and no
        // WebSocket handshake is ever answered.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let urls = [format!("ws://127.0.0.1:{port}/v2?apikey=s3cr3t")];
        let rpc_timeout = Duration::from_millis(200);
        let started = Instant::now();

        let err = connect(&urls, 0, rpc_timeout).await.err().unwrap();

        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(
            err.to_string(),
            "no answer from chain.urls[0] within 200ms; a plain connect said: no answer within 200ms"
        );
        let debug = format!("{err:?}");
        for part in ["127.0.0.1", &port.to_string(), "s3cr3t"] {
            assert!(!debug.contains(part), "{debug}");
        }
    }

    #[tokio::test]
    async fn connect_refuses_a_url_that_sends_the_key_in_the_clear() {
        let urls = ["ws://node.example/v2?apikey=s3cr3t".to_owned()];

        let err = connect(&urls, 0, Duration::from_secs(90))
            .await
            .err()
            .unwrap();

        assert_eq!(
            err.to_string(),
            format!("cannot connect to chain.urls[0]: {INSECURE_URL}")
        );
    }

    #[tokio::test]
    async fn connect_to_a_missing_url_fails_at_once() {
        let urls = ["wss://node.example/key".to_owned()];

        let err = connect(&urls, 1, Duration::from_secs(90))
            .await
            .err()
            .unwrap();

        assert_eq!(
            err.to_string(),
            "cannot connect to chain.urls[1]: chain.urls holds 1 URLs"
        );
    }

    #[test]
    fn redact_removes_the_url_its_host_and_its_key() {
        let url = "wss://archive.node.example:443/ws/k3y-in-the-path?apikey=s3cr3t";
        let quoted = [
            format!("RPC error: insecure URL: {url}"),
            "No IP address found for this hostname: archive.node.example".to_owned(),
            "redirected with status code: 301 and location: https://other.example/k3y-in-the-path/"
                .to_owned(),
            "status 403 for /ws?apikey=s3cr3t".to_owned(),
        ];

        let redacted = quoted.map(|text| redact(&text, url));

        assert_eq!(
            redacted,
            [
                "RPC error: insecure URL: <redacted>",
                "No IP address found for this hostname: <redacted>",
                "redirected with status code: 301 and location: https://other.example/<redacted>/",
                "status 403 for /<redacted>?<redacted>=<redacted>",
            ]
        );
    }

    #[test]
    fn redact_leaves_a_text_that_quotes_nothing_alone() {
        let text = "Connection rejected with status code: 403";

        assert_eq!(redact(text, "wss://node.example/key"), text);
    }
}
