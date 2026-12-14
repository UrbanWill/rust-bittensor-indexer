# Error handling

This document describes the error types in each crate, how the indexer decides whether to retry an error or stop, and what the API returns to a client.

## Each library crate owns one error enum

Library crates define their errors with `thiserror`. Only the binary uses `anyhow`, to add context at startup and to report the error that stops the process. No library function returns `anyhow::Error`. The caller of a library function can then match on the variant and decide what to do.

```rust
// crates/chain
/// A node call. `block` is `None` for the read of the finalized head, whose number is not known
/// yet. It shows as `chain_getBlockHash at block 9699400`, or as
/// `chain_getFinalizedHead for the finalized head`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Call { pub method: &'static str, pub block: Option<BlockNumber> }

#[derive(Debug, thiserror::Error)]
pub enum ChainError {
    #[error("{call}: the node connection was lost, and the client is reconnecting")]
    Disconnected { call: Call, #[source] source: Box<subxt::Error> },
    #[error("{call}: the node limited the request rate with code {code}")]
    RateLimited { call: Call, code: i32 },
    #[error("{call} timed out after {after:?}")]
    Timeout { call: Call, after: Duration },
    #[error("{call} failed on the node with code {code}: {message}")]
    ServerError { call: Call, code: i32, message: String },
    #[error("{method} at block {block}: the node does not have the block yet")]
    BlockNotFound { method: &'static str, block: BlockNumber },
    #[error("{method} at block {block}: the node has not finalized the block, which an earlier answer reported as finalized")]
    BlockNotFinalized { method: &'static str, block: BlockNumber },
    #[error("{method} at block {block}: the block is past every finalized head the node has reported")]
    BlockPastHead { method: &'static str, block: BlockNumber },
    #[error("{method}: the node has no header for the finalized head it reported")]
    HeadNotFound { method: &'static str },
    #[error("{method} at block {block}: the answer lacks {missing} of the {asked} keys asked for, and holds {unasked} keys that were not asked for")]
    StorageKeysMismatch { method: &'static str, block: BlockNumber, asked: usize, missing: usize, unasked: usize },
    #[error("{method} at block {block}: the node keeps no state for the block, and answered with code {code}. Set chain.urls to an archive node")]
    StatePruned { method: &'static str, block: BlockNumber, code: i32 },
    #[error("no metadata for spec {0}")]
    MetadataMissing(SpecVersion),
    #[error("the metadata of spec {expected} was to be fetched at block {block}, whose state runs spec {found}")]
    SpecMismatch { block: BlockNumber, expected: SpecVersion, found: SpecVersion },
    #[error("runtime_version stores metadata for spec {expected} that declares {found}. Clear it as docs/operations.md says, and the next run fetches it again")]
    StoredMetadataMismatch { expected: SpecVersion, found: Option<SpecVersion> },
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error(transparent)]
    Math(#[from] MathError),
    #[error("{call}: unclassified node error{}: {message}", code_text(*.code))]
    Unknown { call: Call, code: Option<i32>, message: String },
    #[error("{0}")]
    Unexpected(String),
}

#[derive(Debug, thiserror::Error)]
#[error("decode {item} at block {block} (spec {spec})")]
pub struct DecodeError {
    pub kind: DecodeKind,
    pub block: BlockNumber,
    pub spec: SpecVersion,
    pub item: &'static str,
    #[source]
    pub reason: Box<dyn std::error::Error + Send + Sync>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeKind {
    /// A storage value or a runtime API response.
    State,
    /// An event that the `events` job indexes (release 2).
    Event,
}

// crates/store
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("not found")]
    NotFound,
    #[error("value {value} does not fit column {column}")]
    Overflow { column: &'static str, value: i128 },
    #[error(transparent)]
    Db(sqlx::Error),
}
```

`Disconnected` carries the `subxt::Error` it came from, and boxes it, because it is 240 bytes by value. Unboxed, it trips `clippy::result_large_err` on every function that returns `Result<_, ChainError>`, and CI runs Clippy with `-D warnings` ([D22](../decisions.md#d22-classify-chain-errors-by-what-the-node-sends-and-bound-the-clients-waits-with-our-own-timeouts)). `Unknown` keeps the text of its `subxt::Error`, and `ServerError` the node's message. `SubxtSource` redacts the node's URL, its host, and its key from both with the rule that `connect` applies to its own errors, because a gateway in front of the node can quote the URL in an answer.

An error carries the context that a person needs to reproduce it. Each variant that a node call returns names the RPC method and the block, and the JSON-RPC code when the node answered with one. `RateLimited`, `ServerError`, and `StatePruned` always come from a coded answer, and `Unknown` carries the code when there was one. `BlockNotFound` and `BlockPastHead` carry no code, because they come from a `null` answer as often as from an error answer, and the text of the answer is what classifies them. `DecodeError` names the block, the spec, and the storage item, runtime API, or event, so the log line alone tells you which fixture to record.

`Unexpected` holds a message of the indexer's own, such as two answers of the node that contradict each other, or a fixture that lacks a value. It stops the process. Such a message never travels inside a `subxt::Error`, so `Unknown` means only an error of the node client that no arm classifies.

`Overflow` holds an `i128`, so it can report a `u128` such as `SubnetVolume` or the raw bits of a fixed-point value. The `NUMERIC(39,0)` columns need sqlx's `bigdecimal` feature, because sqlx has no `i128` mapping.

`StoreError` implements `From<sqlx::Error>` by hand instead of with `#[from]`. A blanket conversion would put `RowNotFound` into `Db`, and the API would answer 500 where it means 404.

```rust
impl From<sqlx::Error> for StoreError {
    fn from(err: sqlx::Error) -> Self {
        match err {
            sqlx::Error::RowNotFound => Self::NotFound,
            other => Self::Db(other),
        }
    }
}
```

## Classify errors in one place

Each error enum implements one method that says what the runner does with it.

```rust
pub enum Disposition {
    /// Retry the operation with backoff.
    Retry,
    /// Stop this job. Other jobs continue.
    StopJob,
    /// Stop every job and exit with code 1.
    StopProcess,
}

impl ChainError {
    pub fn disposition(&self) -> Disposition {
        match self {
            Self::Disconnected { .. }
            | Self::RateLimited { .. }
            | Self::Timeout { .. }
            | Self::ServerError { .. }
            | Self::BlockNotFound { .. }
            | Self::BlockNotFinalized { .. }
            | Self::HeadNotFound { .. }
            | Self::StorageKeysMismatch { .. } => Disposition::Retry,
            Self::Decode(DecodeError { kind: DecodeKind::State, .. }) => Disposition::StopJob,
            Self::Decode(DecodeError { kind: DecodeKind::Event, .. }) => Disposition::StopProcess,
            Self::StatePruned { .. } | Self::BlockPastHead { .. } => Disposition::StopProcess,
            Self::MetadataMissing(_)
            | Self::SpecMismatch { .. }
            | Self::StoredMetadataMismatch { .. }
            | Self::Math(_)
            | Self::Unknown { .. }
            | Self::Unexpected(_) => Disposition::StopProcess,
        }
    }
}
```

`StoreError::disposition` returns `Retry` for these errors ([D16](../decisions.md#d16-set-the-stores-rules-for-migrations-writes-and-tests)).

- A pool timeout, `sqlx::Error::PoolTimedOut`, and `StoreError::PoolBusy`, which a read of the API returns in its place when every connection of the pool stayed in use.
- A lost connection, `sqlx::Error::Io`. A connection reset by a database restart arrives this way, and the pool recovers in 262 ms with no new pool.
- The PostgreSQL codes `57P01` (admin shutdown), `57P02` (crash shutdown), and `57P03` (cannot connect now), which all mean the server went away. A dropped connection arrives first as `57P01`, then as `Io(UnexpectedEof)`.
- The PostgreSQL codes `40001` (serialization failure), `40P01` (deadlock), and `57014` (statement timeout).

It returns `StopProcess` for everything else, including constraint violations, `Overflow`, `StaleCommit`, and `IngestRunning`. A constraint violation means the code wrote data it should not have, and a retry writes the same data again. `StaleCommit` and `IngestRunning` both mean that another ingest process writes the database ([ingestion](03-ingestion.md#one-ingest-process-per-database)). A retry cannot change that, and the process that is behind must be the one that stops. `40001`, `40P01`, `57014`, `57P01`, `Io`, `PoolTimedOut`, and a constraint violation have each been produced against PostgreSQL.

The `match` on our own enums has no wildcard arm. Adding a variant fails the build until someone decides how the runner handles it. The inner match on `sqlx::Error` needs one, because that enum is `#[non_exhaustive]` (`sqlx-core-0.8.6/src/error.rs:31`) and SQLSTATEs are strings.

### Release 1 stops the process for `StopJob` too

Every release 1 job feeds a data route. If one job stopped while the others ran, the process would look healthy, `up` would stay 1, and the stopped job's route would keep serving data that grows older with every block. So in release 1 the runner handles `StopJob` exactly like `StopProcess`. The process exits, the restart retries from the checkpoint, and `IndexerStalled` fires if the job still cannot pass the block. [Observability](07-observability.md#alert-on-symptoms) defines that alert.

Release 2 adds jobs that no release 1 route reads. For those, `StopJob` stops only the job. Finding B4 of [improvements](../improvements.md) revisits the rule for release 1.

### Classify `subxt::Error` when it enters the crate

`subxt::Error` is `#[non_exhaustive]` (`subxt-0.50.3/src/error.rs:31`), so a `match` on it needs a wildcard. That wildcard lives in exactly one function. Every node call in `crates/chain` goes through two functions ([D21](../decisions.md#d21-call-the-node-in-two-layers)). `SubxtSource` wraps each raw request in its method `classified`, which turns `subxt::Error` into `ChainError` and gives `classify` the highest finalized head the source has read. `Chain::call` wraps each `BlockSource` method in the retry, and passes the method its `Gate`. A source sends each node request through `Gate::send`, which applies the permit, the rate token, and the timeout, and counts each `Disconnected` result in `bt_rpc_disconnects_total`, which [observability](07-observability.md#node-and-database) defines ([D91](../decisions.md#d91-pass-the-request-gate-to-each-blocksource-method)). `Chain::call` takes a closure, because each attempt needs a new future.

```rust
// crates/chain/src/source/subxt.rs
impl SubxtSource {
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
                let class = classify(err, call, spec, self.seen_head(), started.elapsed());
                redacted(class, &self.url)
            })
        })
        .await
    }
}

// crates/chain/src/gate.rs
impl Gate {
    pub(crate) async fn send<T>(&self, call: Call, request: impl Future<Output = Result<T, ChainError>>) -> Result<T, ChainError> {
        let _permit = self.limits.admit(self.worker).await?;
        let result = match tokio::time::timeout(self.limits.timeout, request).await {
            Err(_elapsed) => Err(ChainError::Timeout { call, after: self.limits.timeout }),
            Ok(result) => result,
        };
        if let Err(ChainError::Disconnected { .. }) = &result {
            metrics::counter!("bt_rpc_disconnects_total").increment(1);
        }
        result
    }
}

// crates/chain/src/lib.rs
impl<S: BlockSource> Chain<S> {
    async fn call<T, Fut>(&self, operation: &'static str, block: Option<BlockNumber>, request: impl FnMut() -> Fut) -> Result<T, ChainError>
    where
        Fut: Future<Output = Result<T, ChainError>>,
    {
        let retried = Retried { retrying: &self.retrying, operation, block };
        match retry_with_backoff(&self.gate.limits.retry, &self.token, &retried, request).await {
            RetryOutcome::Done(value) => Ok(value),
            RetryOutcome::Failed(err) => Err(err),
            RetryOutcome::Cancelled(last) => Err(ChainError::Cancelled(Box::new(last))),
        }
    }

    pub async fn block_ref(&self, n: BlockNumber) -> Result<BlockRef, ChainError> {
        self.call("block_ref", Some(n), || self.source.block_ref(&self.gate, n)).await
    }
}

fn classify(
    err: subxt::Error,
    call: Call,
    spec: Option<SpecVersion>,
    head: Option<BlockNumber>,
    elapsed: Duration,
) -> ChainError {
    let unknown = |err: &subxt::Error, code| ChainError::Unknown { call, code, message: err.to_string() };
    // subxt decodes only runtime API results here, so `spec` is the block's state spec. Storage
    // decodes through frame-decode with `executed_by` and builds its own `DecodeError`.
    // `spec` is None inside `block_ref` and `finalized_head`, which decode no runtime value.
    let decode = |err: subxt::Error| match (spec, call.block) {
        (Some(spec), Some(block)) => ChainError::Decode(DecodeError { kind: DecodeKind::State, block, spec, item: call.method, reason: Box::new(err) }),
        _ => unknown(&err, None),
    };
    let mut code = None;
    match rpc_error(&err) {
        Some(RpcsError::DisconnectedWillReconnect(_)) => return ChainError::Disconnected { call, source: Box::new(err) },
        Some(e) if is_request_timeout(e) => return ChainError::Timeout { call, after: elapsed },
        Some(RpcsError::User(answer)) => {
            code = Some(answer.code);
            match (NodeAnswer::of(answer), call.block) {
                (Some(NodeAnswer::RateLimited), _) => return ChainError::RateLimited { call, code: answer.code },
                (Some(NodeAnswer::StatePruned), Some(block)) => {
                    return ChainError::StatePruned { method: call.method, block, code: answer.code };
                }
                (Some(NodeAnswer::UnknownBlock), _) => return not_found(call, head),
                (Some(NodeAnswer::ServerError), _) => {
                    return ChainError::ServerError { call, code: answer.code, message: answer.message.clone() };
                }
                (Some(NodeAnswer::StatePruned) | None, _) => {}
            }
        }
        Some(RpcsError::Decode(_) | RpcsError::Deserialization(_)) => return decode(err),
        _ => {}
    }
    if err.is_disconnected_will_reconnect() {
        return ChainError::Disconnected { call, source: Box::new(err) };
    }
    match err {
        subxt::Error::OnlineClientAtBlockError(OnlineClientAtBlockError::BlockNotFound { .. }) => not_found(call, head),
        subxt::Error::OfflineClientAtBlockError(OfflineClientAtBlockError::MetadataNotFound { spec_version }) => {
            ChainError::MetadataMissing(SpecVersion(spec_version))
        }
        subxt::Error::OtherCodecError(_)
        | subxt::Error::StorageValueError(_)
        | subxt::Error::ModuleErrorDecodeError(_)
        | subxt::Error::RuntimeApiError(RuntimeApiError::CouldNotDecodeResponse(_))
        | subxt::Error::StorageError(StorageError::NoValueFound) => decode(err),
        subxt::Error::EventsError(ref e) if !matches!(e, EventsError::CannotFetchEventBytes(_)) => decode(err),
        other => unknown(&other, code),
    }
}

/// A block at or below `head`, the highest finalized head the node has reported, exists, so the
/// node lags and a retry can find it. Nothing says that any other block exists. A call for the
/// finalized head has no block, and the head it asked for is the one the node does not know.
fn not_found(call: Call, head: Option<BlockNumber>) -> ChainError {
    let method = call.method;
    match call.block {
        None => ChainError::HeadNotFound { method },
        Some(block) if head.is_some_and(|head| block <= head) => ChainError::BlockNotFound { method, block },
        Some(block) => ChainError::BlockPastHead { method, block },
    }
}

enum NodeAnswer { RateLimited, StatePruned, UnknownBlock, ServerError }

impl NodeAnswer {
    /// Reads a JSON-RPC error answer by its code and its message.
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

/// JSON-RPC codes treated as "slow down".
const RATE_LIMIT_CODES: [i32; 2] = [-32029, -32004];
const STATE_PRUNED: &str = "state already discarded";
const UNKNOWN_BLOCK: [&str; 2] = ["unknownblock", "unknown block"];
const SERVER_ERROR_CODES: [i32; 2] = [-32603, -32000];

/// The client's own request timeout. The plain client boxes jsonrpsee's `RequestTimeout` bare inside
/// `subxt::rpcs::Error::Client`. The reconnecting client boxes it inside its own `Error::RpcError`.
fn is_request_timeout(err: &RpcsError) -> bool { /* in crates/chain/src/source/classify.rs */ }
```

`classify` is in `crates/chain/src/source/classify.rs`. Its unit tests, and the tests of `crates/chain/tests/node_errors.rs` against a scripted JSON-RPC server, check the arms against the errors that a dropped socket, a rate limit, a bad block, and a hung call produce on subxt 0.50.3 ([D22](../decisions.md#d22-classify-chain-errors-by-what-the-node-sends-and-bound-the-clients-waits-with-our-own-timeouts)). `classify` takes the call and the spec, not a `BlockRef`, because the first calls of a read have no `BlockRef` yet. `spec` is `None` for the calls inside `block_ref` and `finalized_head`. The read of the finalized head has no block, so its `Call` holds `None`, and neither an error nor the warning of a retry shows a placeholder block. `DecodeError.spec` is the spec of the metadata used for the decode. That is `executed_by` for storage and events, and `state` for a runtime API result. `MetadataMissing` takes the spec from the error itself.

- `rpc_error` finds the `subxt::rpcs::Error` wherever subxt nested it. A raw legacy call puts it in `OtherRpcClientError`, and subxt's own calls put it inside a `BackendError` in `StorageError::CannotFetchValue`, `RuntimeApiError::CannotCallApi`, and the other fetch wrappers. The wrappers hold the `BackendError` without `#[source]`, so `Error::source()` cannot reach it, and `rpc_error` names each wrapper. Raw legacy calls need `.map_err(subxt::Error::from)` before they reach `classified`.
- `DisconnectedWillReconnect` is `Disconnected`. A raw call in flight when the socket drops gets it, and subxt does not replay that call. subxt replays its own backend calls internally, in a loop with no backoff, so they return `Ok` after the reconnect. A call made while the socket is down queues and waits, with no error, until `chain.rpc_timeout`.
- The client's own `RequestTimeout` is `Timeout`, with the time the call ran. The outer `chain.rpc_timeout` fires first, so this arm is a backstop. Without it, a hung call that reaches the client's timeout surfaces as `OtherRpcClientError(Client(RpcError(RequestTimeout)))`, falls through to `Unknown`, and stops the process.
- A JSON-RPC user error whose code is in `RATE_LIMIT_CODES`, `-32029` or `-32004`, is `RateLimited`. The node sends `-32029`. The arm matches these codes, because subxt's `is_rpc_limit_reached` (`subxt-0.50.3/src/error.rs:137`) matches only chainHead's `limitReached` response. subxt does not retry a `-32029`. It returns the error after one request.
- A message that holds `State already discarded` is `StatePruned`, and it stops the process. A node that prunes state answers the same on every attempt, so a retry only delays the message. The message names the block and says that `chain.urls` needs an archive node.
- A message that holds `UnknownBlock` or `unknown Block` is an unknown block. The node sends it under 4003 on `state_getStorage`, `state_call` and `state_getKeysPaged`, and under 4001 on `state_queryStorageAt`. `not_found` turns it into `BlockNotFound`, which retries, when the block is at or below the highest finalized head that `finalized_head` has read on the source. Such a block exists, so the node that answered is behind. Any other block is `BlockPastHead`, which stops the process, because nothing says that the block exists.
- Both messages are matched under any code and without regard to case. The node has no code of its own for either, and a gateway in front of the node can change the code.
- `-32603` and `-32000` are `ServerError`, which retries. They say that the node failed, not that the request is wrong.
- `StorageKeysMismatch` does not come from `classify`. `SubxtSource::storage` returns it when the key set of a `state_queryStorageAt` answer is not the key set of the request: a key is left out, or a key was not asked for. A node answers every key, with `null` for a key that has no value, and the decoder reads that `null` as the item's metadata default, such as a take of 11,796 for `Delegates`. A key the answer leaves out is not such a `null`. The error retries, because the request is right and the answer is not whole, so the same request can get a whole answer. `chain.rpc_retry_for` bounds the retries ([D64](../decisions.md#d64-fail-a-storage-answer-whose-keys-are-not-the-keys-asked-for-and-retry-it)).
- `MetadataMissing` comes from the subxt error that means it. `MetadataNotFound` comes only from `OfflineClient::at_block`, which returns it for a spec with no metadata registered. `OnlineClient` fetches missing metadata from the node instead.
- `SpecMismatch` and `StoredMetadataMismatch` do not come from `classify`. `Chain::metadata` returns them when the metadata it would use for a spec belongs to another spec ([D85](../decisions.md#d85-check-a-specs-metadata-against-the-spec-before-it-is-used-or-stored)). Both stop the process, because a retry finds the same metadata.
- Codec and storage-decode errors are `Decode`. A retry would decode the same bytes again.
- Anything else is `Unknown` and stops the process. That includes 4003 for a failing runtime API, and 4002 for a `state_getKeysPaged` count above 1000, each of which means the code asked for something wrong, so a retry would fail the same way. It also includes the plain client's `RestartNeeded`, after which every call fails the same way. A new subxt variant then shows up as a stop with its message in the log, never as a silent retry loop.
- Event decoding (release 2) uses `decode_fields_unchecked_as::<T>()` and builds its `DecodeError` with `DecodeKind::Event` at the decoder, not here.

One function, `retry_with_backoff(policy, token, retried, op)`, retries any operation whose error says `Retry`. Only its backoff sleep selects on the token. An attempt never does, so a commit is never dropped halfway. [Ingestion](03-ingestion.md#retry-node-requests) gives the backoff settings. The policy bounds the retries by time, not by a count of attempts. Once the operation has gone `give_up_after` without a success, the function returns `RetryOutcome::Failed` with the last error, and that error stops the process. A cancel of the token returns `RetryOutcome::Cancelled`, which `Chain::call` turns into `ChainError::Cancelled`. The read stage and the head tracker stop cleanly on that variant, and the writer on `Cancelled`. The time is `chain.rpc_retry_for` for a node call and `ingest.commit_retry_for` for a commit ([D42](../decisions.md#d42-bound-a-retry-by-time-without-a-success-and-poll-the-head-again-after-a-failed-poll)). `retried` names the worker, the operation, and the block in the warning that each wait after the first logs, and it holds the count behind `bt_job_retrying{worker}`.

One other place repeats an operation after an error. The head tracker polls every 3 s, so a poll that fails with a `Retry` error is made again at the next tick. The tracker ends the run on an error of another class, or once no poll has succeeded for `chain.rpc_retry_for`.

`BlockNotFound` retries because a node that lags returns it for a block that the node will soon have. Three requests answer `null` and no error for a block the node does not have: `chain_getBlockHash`, `chain_getHeader`, and `state_getStorageHash` of `:code`. The call that receives the `null` passes the block to `not_found` itself. A `null` header for the hash that the node gave as its finalized head is `HeadNotFound`, which retries.

`SubxtSource` looks a block up by number only at or below the finalized head of the node's latest answer ([chain data](02-chain-data.md#read-a-block-at-the-hash-the-node-finalized)). A block above that head is not looked up. It is `BlockNotFinalized`, which retries, when an earlier answer reported a finalized head at or past it, and `BlockPastHead` otherwise.

[D22](../decisions.md#d22-classify-chain-errors-by-what-the-node-sends-and-bound-the-clients-waits-with-our-own-timeouts) gives the reason for each arm. `crates/chain/tests/node_errors.rs` sends each answer from a JSON-RPC server and asserts the variant, its disposition, and the raw requests of the call ([quality](09-quality.md#test-the-node-client-against-a-json-rpc-server)).

**Connecting.** The chain crate builds its client with subxt's reconnecting RPC client. That client sits behind the `reconnecting-rpc-client` feature, which is not a default, so the manifest names it. It retries one URL forever and never fails over to another URL.

- It also retries forever inside `build` (`subxt-rpcs-0.50.3/src/client/reconnecting_rpc_client/mod.rs:331-334`), so a wrong URL would hang at startup with no error. `connect` therefore wraps the build in `tokio::time::timeout(chain.rpc_timeout, builder.build(url))` ([D22](../decisions.md#d22-classify-chain-errors-by-what-the-node-sends-and-bound-the-clients-waits-with-our-own-timeouts)).
- On that timeout, `connect` makes one plain `RpcClient::from_url` attempt and puts that attempt's error in the message. A wrong key reports `Rejected { status_code: 403 }` and a wrong path 404, both in about 0.3 s, and neither error text holds the key or the host.
- The message names the URL's index in `BT_CHAIN__URLS`, never the URL, because the URL can hold a key.
- A URL with no key connects. The gateway accepts it and allows 10 calls a second, so it fails later as `RateLimited` retries, not at startup.

**Timeouts.** `chain.rpc_timeout` (default 90 s, [D23](../decisions.md#d23-cap-the-call-rate-with-a-one-token-bucket-not-only-the-calls-in-flight)) bounds every node call. It covers the call only, not the wait for a permit and a rate token before it. A hung call therefore releases its RPC permit, and the call is recorded in `bt_rpc_request_seconds` with `outcome="timeout"`. An error answer from the node takes 25 to 60 s, and one basket call took up to 33.5 s.

The client has its own timeout too, 60 s by default, which is below `chain.rpc_timeout`. `connect` builds the client as `ReconnectingRpcClient::builder().request_timeout(chain.rpc_timeout + 30 s)`, so the outer timeout always fires first. When a node lists `archive_v1_*` methods, as the keyed node does, `runtime_apis().call_raw` tries `archive_v1_call` and then `state_call`, so it fails only after two client timeouts, 120 s at the client's default. The outer `tokio::time::timeout` bounds that too.

## What each error does

| Error | Where | Disposition | Action |
|---|---|---|---|
| `Disconnected`, `RateLimited`, `Timeout`, `ServerError`, `BlockNotFound`, `BlockNotFinalized`, `HeadNotFound`, or `StorageKeysMismatch` | Any job read | `Retry` | Retry with backoff. After `chain.rpc_retry_for` without a success, stop the process |
| `StatePruned`: the node keeps no state for the block | Any job read | `StopProcess` | Stop the process. The message says that `chain.urls` needs an archive node |
| `BlockPastHead`: the node has reported no finalized head at or past the block, so nothing says that it exists | Any node call | `StopProcess` | Stop the process |
| Runtime API not present at a spec | Any job read | none | Not an error. The job picks its era from the spec before it calls, as [chain data](02-chain-data.md) describes |
| Decode error on a storage value or runtime API response | Any job read | `StopJob` | In release 1, stop the process. In release 2, stop only the job when no release 1 route reads it |
| Decode error on an indexed event | `events` job (release 2) | `StopProcess` | Stop the process |
| `Unknown` node error or `MetadataMissing` | Any job read | `StopProcess` | Stop the process |
| `SpecMismatch` or `StoredMetadataMismatch`: the metadata for a spec belongs to another spec | Any job read | `StopProcess` | Stop the process. For a stored row, [clear it](../operations.md#clear-metadata-stored-under-the-wrong-spec) |
| Lost connection (`Io`, `57P01` to `57P03`), pool timeout, serialization failure, deadlock, or statement timeout | Any writer | `Retry` | Roll back the transaction. Retry the whole batch. After `ingest.commit_retry_for` without a success, stop the process |
| A `Retry` error from a node call or from the write to `chain_head` | Head tracker | `Retry` | Log a warning and poll again at the next tick. After `chain.rpc_retry_for` with no poll that succeeded, stop the process |
| Constraint violation or `Overflow` | Any writer | `StopProcess` | Stop the process |
| `IngestRunning`: another session holds the ingest lock | `ingest` at start | `StopProcess` | Exit with code 1 before any job starts. The message says that another ingest runs against this database |
| `StaleCommit`: the job's checkpoint is above the last block of the batch | Any writer | `StopProcess` | Roll back the transaction and stop the process. The newer rows stay |
| The job's checkpoint is at the last block of the batch | Any writer | none | Not an error. An earlier attempt committed the batch and its reply was lost. Write nothing |
| A channel closes before its end-of-range message | Runner | `StopProcess` | Stop the process. An upstream task died |
| A task panics | Runner | `StopProcess` | Stop the process. The error names the task that panicked |
| Open reconcile request at the folder's next block | Position folder (release 2) | none | Wait. Not an error |
| `SIGTERM` or `SIGINT` | Supervisor | none | Commit what each writer holds, then exit with code 0 |
| A task still running at `shutdown_timeout` after a signal | Supervisor | none | Abort it, log a warning that says how many tasks it aborted, and still exit with code 0. The abort rolls back its transaction |
| A signal while a writer waits in a commit backoff | Writer | none | Give up the batch and exit with code 0. The commit's retry returns `RetryOutcome::Cancelled`. A fatal error is `Failed` and stays an error ([D18](../decisions.md#d18-give-every-job-one-trait-and-build-the-runner-from-a-spawned-read-stage-and-a-batching-writer)). The next run writes the same blocks again |

"Stop the process" always runs the same steps. The supervisor cancels the root `CancellationToken`. Every writer commits the rows it holds and the rows already in its channel, because those rows belong to blocks before the failure and the write is idempotent ([ingestion](03-ingestion.md#stop-cleanly-and-fail-loudly)). Then the process exits with code 1.

### A decode failure stops the job

No job skips a value that it fails to decode. A skipped `TotalHotkeyAlpha` page makes `weighted_stake` wrong, and nothing would show it until someone compared it with the chain. A stop shows up within minutes. `IndexerStalled` fires, the log names the block and the item, and the checkpoint stays before the bad block.

To recover, record the failing block as a fixture with `bt-indexer fixture record --block <n> --case <name> --read <job>` ([D34](../decisions.md#d34-keep-one-fixture-per-test-case-and-record-it-by-running-the-jobs-own-read)), add the decoder for the new shape with a test on that fixture, and deploy. The job restarts from its checkpoint and decodes the block.

In release 2 the `events` job filters events by name before decoding. A new event in a runtime upgrade therefore never stops it. A new shape of an event that we index does.

### Every failure ends the process

The supervisor holds every task of a run in one `tokio_util::task::JoinMap`, keyed by a `Task`: the head tracker, the gap check, the metadata store, and each job's read stage and writer. Every task returns `Result<(), RunnerError>`. The supervisor takes the first `Err` from `join_next`, or the first `JoinError`, which `JoinMap` returns with the task's key, so a panic names its task too. It logs that error at `error` level with `task` (`head`, `gap_check`, `metadata_store`, `read`, or `write`), `worker`, and the error chain in `error`, and only then cancels the token. Each task that fails after it is logged at `warn`. `Supervisor::run` returns the first error as a `TaskFailed { task, error }`, whose text is, for example, `the read stage of validators failed`, followed by the `RunnerError`. The one exception is `RunnerError::UpstreamClosed`, which a failed read stage causes in its writer: a later error replaces it as the cause.

`bt-indexer ingest` and `serve` start the logs before anything else that can fail, except the config and, for `serve`, the listener. The error that ends either command is logged at `error` level through `tracing`, as `ingest stopped on an error` with the chain in `error`, before the logs stop, and the process exits with code 1. An error before the logs start, such as a config error, is printed to stderr.

Three rules keep a failure from looking like success.

- **No bare `tokio::spawn` for a stage.** A stage spawned outside the `JoinSet` can panic, and the writer then reads the closed channel as the end of the range. A backfill would exit 0 with blocks missing.
- **The writer finishes only on an explicit end message.** The read stage sends `ToWriter::End` after the last block of its range. A channel that closes before `End` is `RunnerError::UpstreamClosed`, which stops the process. So is a block of a job that keeps a history that passes one its schedule selects, `RunnerError::Skipped` ([ingestion](03-ingestion.md#find-gaps)).
- **A panicking read is an error at its block.** Each read is a `tokio::spawn` of an `async move` block over `Arc` clones of the job and the chain, held in a `tokio_util::task::AbortOnDropHandle`, inside the ordered `buffered` stream ([Ingestion](03-ingestion.md#read-in-order-write-in-one-place)). The stream awaits the handle, so a panic arrives as `RunnerError::ReadPanicked { block, source }` at that block's position, and the read stage returns it as its error. A plain `JoinHandle` would detach the read when the stage stops, and the read would keep its permit.

Every `.await` on a channel, the head watch, or a node call goes through `select!` with `token.cancelled()`, or through `token.run_until_cancelled`. A stage that waits on an empty channel therefore stops at once on cancel, instead of when a shutdown timeout aborts it and drops the batch it holds. A commit runs outside any `select!`, because a commit future dropped by a losing branch loses its batch ([D18](../decisions.md#d18-give-every-job-one-trait-and-build-the-runner-from-a-spawned-read-stage-and-a-batching-writer)).

The supervisor does not restart a stopped job inside the process. Docker or Kubernetes restarts the process, and each job continues from its checkpoint. A process restart and a crash then follow the same recovery path, and that path runs on every deploy, so it is tested all the time. An in-process restart would be a second recovery path that runs only when something has gone wrong.

## Do not panic in library code

The workspace enables these Clippy lints in every library crate, as subtensor does:

```toml
[workspace.lints.clippy]
unwrap_used = "deny"
expect_used = "deny"
indexing_slicing = "deny"
panic = "deny"
as_conversions = "deny"
```

`as_conversions` refuses every `as` cast, because a cast that truncates, wraps, or loses its sign compiles without a word. A conversion uses `From`, or `TryFrom` with the error handled. An integer becomes an `f64` only through `bt_domain::ToF64`, the one place that rounds, in `crates/domain/src/float.rs`. Six sites keep a cast under `#[expect(clippy::as_conversions, reason = "...")]`, each with the proof that the value fits ([D83](../decisions.md#d83-deny-every-as-cast-and-round-to-f64-in-one-place)).

The `domain` crate also denies `arithmetic_side_effects`, with `#![deny(clippy::arithmetic_side_effects)]` at the top of `crates/domain/src/lib.rs`. The attribute sits in the source, because a crate with `[lints] workspace = true` cannot add its own lint in its `Cargo.toml`.

Amount arithmetic uses `checked_add`, `checked_sub`, and `checked_mul`, which return an error on overflow instead of wrapping. A wrapped `u64` in a stake total is a wrong number that looks right. `RaoSum::checked_add` returns `None` where the sum does not fit, and `RaoSum::checked_sub` where the result would be below 0, and the weighted stake of a validator returns `MathError::Overflow`. The API serves each amount as a decimal string of its integer, so no format helper scales an amount ([D27](../decisions.md#d27-hold-amounts-in-u128-and-write-the-format-helpers-lint-clean), finding A5 of [improvements](../improvements.md)).

Tests and the binary's `main` may use `expect` where a failure means the environment is broken, such as a missing configuration file.

The release profile keeps `panic = "unwind"`. A handler panic in the API then becomes a 500 problem response, and a panic in an ingest task becomes a `JoinError` that stops the process.

## The API returns problem details

Handlers return `Result<T, ApiError>`. `ApiError` implements `IntoResponse` and writes an RFC 9457 problem body with `Content-Type: application/problem+json`. Every route keeps the same error format, and each kind of error has its own `type` URI ([API](05-api.md#name-each-kind-of-error-by-one-type-uri)).

```rust
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("{detail}")]
    InvalidParameter { name: String, detail: String },
    #[error("{resource} not found")]
    NotFound { resource: &'static str },
    #[error("method not allowed")]
    MethodNotAllowed,
    #[error("server overloaded")]
    Overloaded,
    #[error("request timed out")]
    Timeout,
    #[error("database unavailable")]
    Unavailable(#[source] StoreError),
    #[error("internal error")]
    Internal(#[source] Box<dyn std::error::Error + Send + Sync>),
}
```

| Variant | Status | `type` | `detail` sent to the client |
|---|---|---|---|
| `InvalidParameter` | 400 | `/problems/invalid-parameter` | The handler's sentence, such as `"the netuid is not a whole number from 0 to 65535"`. `invalid_params` names the parameter |
| `NotFound` | 404 | `/problems/not-found` | The message |
| `MethodNotAllowed` | 405 | `/problems/method-not-allowed` | `"method not allowed"` |
| `Overloaded` | 503, with `Retry-After: 1` | `/problems/overloaded` | `"server overloaded"` |
| `Timeout` | 504 | `/problems/timeout` | `"request timed out"` |
| `Unavailable` | 503, with `Retry-After: 1` | `/problems/unavailable` | `"database unavailable"` |
| `Internal` | 500 | `/problems/internal` | `"internal error"` |

`/readyz` writes the eighth kind, `/problems/not-ready`, itself, with no `Retry-After`.

```json
{
    "detail": "the netuid is not a whole number from 0 to 65535",
    "invalid_params": [{"name": "netuid", "reason": "the netuid is not a whole number from 0 to 65535"}],
    "status": 400,
    "title": "Bad Request",
    "type": "/problems/invalid-parameter"
}
```

That detail is what `NetuidPath` sends for `/v1/subnets/70000/stakes`.

The two routes that return one item answer 404 when it does not exist, with the detail `subnet not found` or `validator not found`. A list under a netuid or a hotkey answers the same 404 when it has no row and the route of its netuid or hotkey answers 404 ([API](05-api.md#validate-every-path-and-query-value)). A query parameter the route does not take, and a parameter given twice, answer 400. A `limit` that is not from 1 to 1,000, a `cursor` that the route did not give, and a `min_stake_rao` that is not a whole number each answer 400, with a detail the handler writes. A hotkey that is not an SS58 address with prefix 42 answers 400, with the detail `the hotkey is not an SS58 address with prefix 42`.

`From<StoreError> for ApiError` maps `NotFound` to `NotFound`. It maps `PoolBusy`, a pool whose connections all stayed in use for the acquire timeout, to `Overloaded`, the 503 of a request over the limit. It maps a lost connection, a pool timeout with room left in the pool, and a query cut by `statement_timeout` (SQLSTATE `57014`) to `Unavailable`, which answers 503 with `Retry-After: 1` ([D25](../decisions.md#d25-shed-load-on-the-compat-routes-and-do-not-rate-limit-or-cache-in-process)). Everything else maps to `Internal`. A slow query therefore reads as an unavailable database, not as a 500 `internal error`. The API pool's `acquire_timeout` of 2 s is shorter than the 10 s request timeout, so a pool that cannot serve answers 503 quickly instead of 504 late. [API](05-api.md#shed-load-instead-of-queueing) explains the overload design.

`Internal` holds a boxed error, not `anyhow::Error`, so the `api` crate does not depend on `anyhow`. For 500 and 503 responses, `into_response` logs the full error chain at `error` level, inside the request span. The client sees a generic message. SQL text and internal messages never reach the client.

### Map every middleware failure to `ApiError`

Some failures never reach a handler. Each one has a mapping, so every response is problem+json.

```rust
async fn middleware_error(err: BoxError) -> ApiError {
    if err.is::<tower::load_shed::error::Overloaded>() {
        ApiError::Overloaded
    } else if err.is::<tower::timeout::error::Elapsed>() {
        ApiError::Timeout
    } else {
        ApiError::Internal(err)
    }
}

fn panic_response(_payload: Box<dyn Any + Send + 'static>) -> Response {
    ApiError::Internal("handler panicked".into()).into_response()
}

let shed = ServiceBuilder::new()
    .layer(HandleErrorLayer::new(middleware_error))
    .layer(tower::timeout::TimeoutLayer::new(Duration::from_secs(10)))
    .load_shed()
    .layer(GlobalConcurrencyLimitLayer::new(cfg.api.max_concurrent_requests));

let app = data
    .layer(shed)
    .merge(ops)
    .fallback(|| async { ApiError::NotFound { resource: "route" } })
    .method_not_allowed_fallback(|| async { ApiError::MethodNotAllowed })
    .layer(
        ServiceBuilder::new()
            .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
            .layer(TraceLayer::new_for_http())
            .layer(axum::middleware::from_fn(http_metrics))
            .layer(PropagateRequestIdLayer::x_request_id())
            .layer(
                CorsLayer::new()
                    .allow_origin(cors::Any)
                    .allow_methods([Method::GET, Method::HEAD])
                    .allow_headers(cors::Any)
                    .expose_headers(cors::Any),
            )
            .layer(CatchPanicLayer::custom(panic_response))
            .layer(CompressionLayer::new()),
    );
```

`data` holds the routes under `/v1`, and `ops` holds `/healthz`, `/readyz`, and `/status`. The timeout and the shed layers wrap the data router only, and the other layers wrap everything ([D25](../decisions.md#d25-shed-load-on-the-compat-routes-and-do-not-rate-limit-or-cache-in-process)). Under overload the data routes shed while `/healthz` keeps answering, so Docker or Kubernetes does not restart a process that is only busy. With a limit of 4 and 8 requests in flight, `/v1/subnets` answered 503 while `/healthz` and `/status` answered 200. [API](05-api.md#shed-load-instead-of-queueing) gives the routes.

| Failure | Source | Response |
|---|---|---|
| No route matches | `Router::fallback` | 404 |
| The route has no handler for the method | `Router::method_not_allowed_fallback` | 405 |
| A handler panics | `CatchPanicLayer::custom` | 500 |
| A data request takes longer than 10 s | `tower::timeout::TimeoutLayer` through `HandleErrorLayer` | 504 |
| `api.max_concurrent_requests` data requests are already in flight | `load_shed` through `HandleErrorLayer` | 503 `server overloaded`, with `Retry-After: 1` |
| Every connection of the pool stays in use for the acquire timeout | `StoreError::PoolBusy` from `Store::conn` | 503 `server overloaded`, with `Retry-After: 1` |
| An extractor rejects the input | `ApiPath` and `ApiQuery` | 400 |

The ops routes have no timeout and are never shed.

Two layers are chosen over look-alikes that behave differently.

- **Use `tower::timeout::TimeoutLayer`, not the one in `tower_http`.** tower-http 0.6.8 deprecates its `TimeoutLayer::new` (since 0.6.7). That layer returns its own 408 response with no body and no content type (`tower-http-0.6.8/src/timeout/service.rs:30`), which `HandleErrorLayer` never sees. The `tower` layer returns an `Elapsed` error, which maps to 504.
- **Use `GlobalConcurrencyLimitLayer`, not `ConcurrencyLimitLayer` or `concurrency_limit(n)`.** `ConcurrencyLimitLayer::layer` creates a new semaphore on every call (`tower-0.5.3/src/limit/concurrency/layer.rs:24-25`), and `Router::layer` calls it once per route. The plain layer still sheds within one route, but each route gets its own semaphore, so the total in flight is the limit times the number of routes. With a limit of 4, 50 concurrent requests on one route gave 4 × 200 and 46 × 503, while the other routes still answered 200. `GlobalConcurrencyLimitLayer` shares one semaphore across every route it wraps.

Against axum 0.8.9, tower 0.5.3, and tower-http 0.6.8, every row of the table above answers with `content-type: application/problem+json`, `access-control-allow-origin`, and an `x-request-id` header. `CorsLayer` and `PropagateRequestIdLayer` sit outside `CatchPanicLayer`, so they add their headers to error responses too.

The problem body has no request ID field, because `IntoResponse` cannot see the request. The `x-request-id` response header carries it on every response. A user reporting a problem sends that ID, and the operator finds the full error in the logs with it.
