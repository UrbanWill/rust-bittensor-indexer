//! The `BlockSource` over one archive node.

use bt_domain::{BlockHash, BlockNumber, BlockRef, SpecAt, SpecVersion};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Instant;
use subxt::config::substrate::H256;
use subxt::config::{Header, RpcConfigFor, SubstrateConfig};
use subxt::rpcs::{LegacyRpcMethods, RpcClient, rpc_params};

use super::classify::{classify, not_found};
use super::connect::redact;
use super::{BlockSource, RuntimeCall, StoragePage, StorageQuery, method};
use crate::{Call, ChainError, Gate, VersionTable};

/// The storage key of the runtime code, `:code` in hex.
const CODE_KEY: &str = "0x3a636f6465";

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
    pub(super) fn new(client: RpcClient, url: String) -> SubxtSource {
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
        gate: &Gate,
        call: Call,
        spec: Option<SpecVersion>,
        request: impl Future<Output = Result<T, subxt::Error>>,
    ) -> Result<T, ChainError> {
        gate.send(call, async {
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
        gate: &Gate,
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
            .classified(gate, call(method::GET_FINALIZED_HEAD), None, async {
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
                    .parent_and_number(gate, hash, call(method::GET_HEADER))
                    .await
                    .map_err(head_not_found)?
                    .ok_or(ChainError::HeadNotFound {
                        method: method::GET_HEADER,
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
    async fn finalized_at_or_past(&self, gate: &Gate, n: BlockNumber) -> Result<(), ChainError> {
        if self.finalized().latest.is_some_and(|head| n <= head) {
            return Ok(());
        }
        let (_, _, head) = self.read_head(gate, Some(n)).await?;
        let method = method::GET_BLOCK_HASH;
        if n <= head {
            Ok(())
        } else if self.seen_head().is_some_and(|highest| n <= highest) {
            Err(ChainError::BlockNotFinalized { method, block: n })
        } else {
            Err(ChainError::BlockPastHead { method, block: n })
        }
    }

    /// Returns the hash of block `n`, which the node has finalized.
    async fn hash(&self, gate: &Gate, n: BlockNumber) -> Result<H256, ChainError> {
        self.finalized_at_or_past(gate, n).await?;
        self.classified(gate, Call::at(method::GET_BLOCK_HASH, n), None, async {
            self.rpc
                .chain_get_block_hash(Some(u64::from(n).into()))
                .await
                .map_err(subxt::Error::from)
        })
        .await?
        .ok_or_else(|| self.not_found(method::GET_BLOCK_HASH, n))
    }

    /// Reads the header at `hash` with `call`, and returns its parent's hash and its number, or
    /// `None` when the node has no such header.
    async fn parent_and_number(
        &self,
        gate: &Gate,
        hash: H256,
        call: Call,
    ) -> Result<Option<(H256, BlockNumber)>, ChainError> {
        let header = self
            .classified(gate, call, None, async {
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
        gate: &Gate,
        hash: H256,
        parent: H256,
        number: BlockNumber,
    ) -> Result<SpecAt, ChainError> {
        Ok(SpecAt {
            executed_by: self.spec_version(gate, parent, number).await?,
            state: self.spec_version(gate, hash, number).await?,
        })
    }

    /// Reads the spec in the state at `hash`. `block` names the block in an error.
    async fn spec_version(
        &self,
        gate: &Gate,
        hash: H256,
        block: BlockNumber,
    ) -> Result<SpecVersion, ChainError> {
        let version = self
            .classified(
                gate,
                Call::at(method::GET_RUNTIME_VERSION, block),
                None,
                async {
                    self.rpc
                        .state_get_runtime_version(Some(hash))
                        .await
                        .map_err(subxt::Error::from)
                },
            )
            .await?;
        Ok(SpecVersion::new(version.spec_version))
    }
}

impl BlockSource for SubxtSource {
    async fn finalized_head(&self, gate: &Gate) -> Result<BlockRef, ChainError> {
        let (hash, parent, number) = self.read_head(gate, None).await?;
        let known = self
            .last_head()
            .filter(|last| last.hash == hash)
            .and_then(|last| last.spec);
        let spec = match known {
            Some(spec) => spec,
            None => {
                let spec = self.spec_at(gate, hash, parent, number).await?;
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

    async fn block_ref(&self, gate: &Gate, n: BlockNumber) -> Result<BlockRef, ChainError> {
        let hash = self.hash(gate, n).await?;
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
            .parent_and_number(gate, hash, Call::at(method::GET_HEADER, n))
            .await?
            .ok_or_else(|| self.not_found(method::GET_HEADER, n))?;

        Ok(BlockRef {
            number,
            hash: BlockHash(hash.0),
            spec: self.spec_at(gate, hash, parent, number).await?,
        })
    }

    async fn storage(
        &self,
        gate: &Gate,
        at: BlockRef,
        q: StorageQuery,
    ) -> Result<StoragePage, ChainError> {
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
                    .classified(
                        gate,
                        Call::at(method::GET_KEYS_PAGED, at.number),
                        spec,
                        async {
                            self.rpc
                                .state_get_keys_paged(&prefix, page, start.as_deref(), Some(hash))
                                .await
                                .map_err(subxt::Error::from)
                        },
                    )
                    .await?;
                let entries = keys.into_iter().map(|key| (key, None)).collect();
                return Ok(StoragePage { entries });
            }
        };
        if keys.is_empty() {
            return Ok(StoragePage::default());
        }

        let sets = self
            .classified(
                gate,
                Call::at(method::QUERY_STORAGE_AT, at.number),
                spec,
                async {
                    self.rpc
                        .state_query_storage_at(keys.iter().map(Vec::as_slice), Some(hash))
                        .await
                        .map_err(subxt::Error::from)
                },
            )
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
                method: method::QUERY_STORAGE_AT,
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

    async fn runtime_api(
        &self,
        gate: &Gate,
        at: BlockRef,
        call: RuntimeCall,
    ) -> Result<Vec<u8>, ChainError> {
        let call_at = Call::at(method::CALL, at.number);
        self.classified(gate, call_at, Some(at.spec.state), async {
            self.rpc
                .state_call(&call.name, Some(&call.args), Some(H256(at.hash.0)))
                .await
                .map_err(subxt::Error::from)
        })
        .await
    }

    async fn code_hash(&self, gate: &Gate, n: BlockNumber) -> Result<[u8; 32], ChainError> {
        let hash = self.hash(gate, n).await?;
        // `LegacyRpcMethods` has no `state_getStorageHash`.
        let code = self
            .classified(gate, Call::at(method::GET_STORAGE_HASH, n), None, async {
                self.client
                    .request::<Option<H256>>(method::GET_STORAGE_HASH, rpc_params![CODE_KEY, hash])
                    .await
                    .map_err(subxt::Error::from)
            })
            .await?
            .ok_or_else(|| self.not_found(method::GET_STORAGE_HASH, n))?;
        Ok(code.0)
    }

    async fn spec(&self, gate: &Gate, n: BlockNumber) -> Result<SpecVersion, ChainError> {
        let hash = self.hash(gate, n).await?;
        self.spec_version(gate, hash, n).await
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
