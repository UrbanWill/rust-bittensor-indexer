#![allow(clippy::unwrap_used)]
//! The node client against a JSON-RPC server: the raw requests each `BlockSource` call sends, and
//! the `ChainError` each answer of a node becomes.
//!
//! The error messages are written by hand after the answers that finding B1 of
//! `docs/improvements.md` quotes. No answer of a real node was recorded.

mod jsonrpc;

use bt_chain::{
    BlockSource, Chain, ChainError, Decodes, RpcLimits, RuntimeCall, Runtimes, StorageQuery,
    SubxtSource, TokenBucket, VersionTable, connect,
};
use bt_domain::{
    BlockHash, BlockNumber, BlockRef, BlockState, Disposition, HasDisposition, SpecAt, SpecVersion,
    Timestamp,
};
use jsonrpc::{Node, Reply, Request};
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use serde_json::{Value, json};
use std::num::NonZeroU32;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const HEAD: BlockNumber = BlockNumber::new(9_699_400);
const HEAD_HASH: u8 = 0x11;
const PARENT_HASH: u8 = 0x10;
const DISCARDED: &str = "Client error: UnknownBlock: State already discarded for \
    0x1111111111111111111111111111111111111111111111111111111111111111";
const DISCARDED_IN_A_RANGE: &str = "Invalid block range: UnknownBlock: State already discarded for \
    0x1111111111111111111111111111111111111111111111111111111111111111";
const HEADER_NOT_FOUND: &str = "Client error: UnknownBlock: Header was not found in the database: \
    0x1111111111111111111111111111111111111111111111111111111111111111";
const HEADER_NOT_FOUND_IN_A_RANGE: &str = "Invalid block range: UnknownBlock: Header was not found \
    in the database: 0x1111111111111111111111111111111111111111111111111111111111111111";
const UNKNOWN_BLOCK_IN_A_CALL: &str = "Client error: Api called for an unknown Block: Header was not \
    found in the database: 0x1111111111111111111111111111111111111111111111111111111111111111";
const RUNTIME_API_FAILED: &str = "Client error: Execution failed: Execution aborted due to trap: \
    wasm trap: wasm `unreachable` instruction executed";

fn hash(byte: u8) -> String {
    format!("0x{}", format!("{byte:02x}").repeat(32))
}

fn header(number: BlockNumber, parent: u8) -> Value {
    json!({
        "parentHash": hash(parent),
        "number": format!("{:#x}", number.get()),
        "stateRoot": hash(0),
        "extrinsicsRoot": hash(0),
        "digest": {"logs": []},
    })
}

fn runtime_version(spec: u32) -> Reply {
    Reply::Result(json!({
        "specName": "node-subtensor",
        "implName": "node-subtensor",
        "authoringVersion": 1,
        "specVersion": spec,
        "implVersion": 1,
        "apis": [],
        "transactionVersion": 1,
        "stateVersion": 1,
    }))
}

fn error(code: i32, message: &'static str) -> Reply {
    Reply::Error { code, message }
}

fn request(method: &str, params: Value) -> Request {
    Request {
        method: method.to_owned(),
        params,
    }
}

fn methods(requests: &[Request]) -> Vec<&str> {
    requests.iter().map(|r| r.method.as_str()).collect()
}

fn metadata_versions() -> RuntimeCall {
    RuntimeCall {
        name: "Metadata_metadata_versions".to_owned(),
        args: vec![],
    }
}

fn variant(err: &ChainError) -> &'static str {
    match err {
        ChainError::Disconnected { .. } => "Disconnected",
        ChainError::RateLimited { .. } => "RateLimited",
        ChainError::ServerError { .. } => "ServerError",
        ChainError::StatePruned { .. } => "StatePruned",
        ChainError::BlockNotFound { .. } => "BlockNotFound",
        ChainError::BlockNotFinalized { .. } => "BlockNotFinalized",
        ChainError::BlockPastHead { .. } => "BlockPastHead",
        ChainError::HeadNotFound { .. } => "HeadNotFound",
        ChainError::StorageKeysMismatch { .. } => "StorageKeysMismatch",
        ChainError::Unknown { .. } => "Unknown",
        _ => "another variant",
    }
}

/// Block `HEAD` as the node below serves it: spec 501 executed it, and its state runs spec 502.
fn head() -> BlockRef {
    BlockRef {
        number: HEAD,
        hash: BlockHash([HEAD_HASH; 32]),
        spec: SpecAt {
            executed_by: SpecVersion::new(501),
            state: SpecVersion::new(502),
        },
    }
}

/// Scripts `node` to serve `head()` as its finalized head and as block `HEAD`.
fn serve_head(node: &Node) {
    node.answer("chain_getFinalizedHead", json!(hash(HEAD_HASH)));
    node.answer("chain_getBlockHash", json!(hash(HEAD_HASH)));
    node.answer("chain_getHeader", header(HEAD, PARENT_HASH));
    node.script(
        "state_getRuntimeVersion",
        [runtime_version(501), runtime_version(502)],
    );
}

async fn node_at_head() -> Node {
    let node = Node::start().await;
    serve_head(&node);

    node
}

async fn source(node: &Node) -> SubxtSource {
    connect(&[node.url()], 0, Duration::from_secs(10))
        .await
        .unwrap()
}

/// A source over `node` that has read the node's finalized head, as the head tracker does
/// before any job reads a block. The node's requests so far are dropped.
async fn source_at_head(node: &Node) -> SubxtSource {
    let source = source(node).await;
    source.finalized_head().await.unwrap();
    node.take_requests();

    source
}

/// Scripts `node` to report block `number` as its finalized head.
fn report_head(node: &Node, number: BlockNumber, hash_byte: u8) {
    node.answer("chain_getFinalizedHead", json!(hash(hash_byte)));
    node.answer("chain_getHeader", header(number, PARENT_HASH));
}

fn with_seed_specs(source: SubxtSource) -> SubxtSource {
    source.with_specs(Arc::new(RwLock::new(VersionTable::seed().unwrap())))
}

#[tokio::test]
async fn finalized_head_sends_four_requests() {
    let node = node_at_head().await;
    let source = source(&node).await;

    let at = source.finalized_head().await.unwrap();

    assert_eq!(at, head());
    assert_eq!(
        node.take_requests(),
        [
            request("chain_getFinalizedHead", Value::Null),
            request("chain_getHeader", json!([hash(HEAD_HASH)])),
            request("state_getRuntimeVersion", json!([hash(PARENT_HASH)])),
            request("state_getRuntimeVersion", json!([hash(HEAD_HASH)])),
        ]
    );
}

#[tokio::test]
async fn block_ref_without_a_spec_table_sends_four_requests() {
    let node = node_at_head().await;
    let source = source_at_head(&node).await;
    serve_head(&node);

    let at = source.block_ref(HEAD).await.unwrap();

    assert_eq!(at, head());
    assert_eq!(
        node.take_requests(),
        [
            request("chain_getBlockHash", json!([HEAD.get()])),
            request("chain_getHeader", json!([hash(HEAD_HASH)])),
            request("state_getRuntimeVersion", json!([hash(PARENT_HASH)])),
            request("state_getRuntimeVersion", json!([hash(HEAD_HASH)])),
        ]
    );
}

#[tokio::test]
async fn block_ref_with_a_spec_table_sends_one_request() {
    let node = node_at_head().await;
    let source = with_seed_specs(source_at_head(&node).await);
    let spec = VersionTable::seed().unwrap().spec_at(HEAD).unwrap();

    let at = source.block_ref(HEAD).await.unwrap();

    assert_eq!(at, BlockRef { spec, ..head() });
    assert_eq!(methods(&node.take_requests()), ["chain_getBlockHash"]);
}

/// A page of a prefix is its keys alone, in one request. A keyed read of the page's keys gets
/// their values in another, so the next page can be listed while the values come.
#[tokio::test]
async fn a_page_of_keys_is_one_request_and_its_values_are_another() {
    let node = Node::start().await;
    node.script(
        "state_getKeysPaged",
        [
            Reply::Result(json!(["0xaa01", "0xaa02"])),
            Reply::Result(json!([])),
        ],
    );
    node.script(
        "state_queryStorageAt",
        [storage_answer(json!([
            ["0xaa01", "0x07"],
            ["0xaa02", null]
        ]))],
    );
    let source = source(&node).await;
    let page_after = |start: Option<Vec<u8>>| {
        let query = StorageQuery::Prefix {
            prefix: vec![0xaa],
            start,
            page: 2,
        };
        source.storage(head(), query)
    };

    let first = page_after(None).await.unwrap();
    let keys: Vec<Vec<u8>> = first.entries.iter().map(|(key, _)| key.clone()).collect();
    let values = source
        .storage(head(), StorageQuery::Keys(keys))
        .await
        .unwrap();
    let last = page_after(Some(vec![0xaa, 2])).await.unwrap();

    assert_eq!(
        first.entries,
        [(vec![0xaa, 1], None), (vec![0xaa, 2], None)]
    );
    assert_eq!(
        values.entries,
        [(vec![0xaa, 1], Some(vec![7])), (vec![0xaa, 2], None)]
    );
    assert!(last.entries.is_empty());
    let at = hash(HEAD_HASH);
    assert_eq!(
        node.take_requests(),
        [
            request("state_getKeysPaged", json!(["0xaa", 2, null, at])),
            request("state_queryStorageAt", json!([["0xaa01", "0xaa02"], at])),
            request("state_getKeysPaged", json!(["0xaa", 2, "0xaa02", at])),
        ]
    );
}

/// The answer of a node to `state_queryStorageAt`: one change set at the head, which holds
/// `changes`.
fn storage_answer(changes: Value) -> Reply {
    Reply::Result(json!([{"block": hash(HEAD_HASH), "changes": changes}]))
}

/// A node answers every key it was asked for, with `null` for a key that has no value. A key
/// that the answer leaves out is not such a key, and its value is not the item's default.
#[tokio::test]
async fn a_storage_answer_that_leaves_a_key_out_is_an_error_and_retryable() {
    let node = Node::start().await;
    node.script(
        "state_queryStorageAt",
        [storage_answer(json!([
            ["0xaa01", "0x07"],
            ["0xaa03", null]
        ]))],
    );
    let source = source(&node).await;
    let keys = vec![vec![0xaa, 1], vec![0xaa, 2], vec![0xaa, 3], vec![0xaa, 4]];

    let err = source
        .storage(head(), StorageQuery::Keys(keys))
        .await
        .unwrap_err();

    assert_eq!(variant(&err), "StorageKeysMismatch");
    assert_eq!(
        err.to_string(),
        "state_queryStorageAt at block 9699400: the answer lacks 2 of the 4 keys asked for, and \
         holds 0 keys that were not asked for"
    );
    assert_eq!(err.disposition(), Disposition::Retry);
}

#[tokio::test]
async fn a_storage_answer_with_a_key_that_was_not_asked_for_is_an_error() {
    let node = Node::start().await;
    node.script(
        "state_queryStorageAt",
        [storage_answer(json!([
            ["0xaa01", "0x07"],
            ["0xaa09", "0x08"]
        ]))],
    );
    let source = source(&node).await;

    let err = source
        .storage(head(), StorageQuery::Keys(vec![vec![0xaa, 1]]))
        .await
        .unwrap_err();

    assert_eq!(
        err.to_string(),
        "state_queryStorageAt at block 9699400: the answer lacks 0 of the 1 keys asked for, and \
         holds 1 keys that were not asked for"
    );
    assert_eq!(err.disposition(), Disposition::Retry);
}

#[tokio::test]
async fn a_key_asked_for_twice_gets_its_value_both_times() {
    let node = Node::start().await;
    node.script(
        "state_queryStorageAt",
        [storage_answer(json!([
            ["0xaa01", "0x07"],
            ["0xaa02", null]
        ]))],
    );
    let source = source(&node).await;
    let keys = vec![vec![0xaa, 1], vec![0xaa, 2], vec![0xaa, 1]];

    let page = source
        .storage(head(), StorageQuery::Keys(keys))
        .await
        .unwrap();

    assert_eq!(
        page.entries,
        [
            (vec![0xaa, 1], Some(vec![7])),
            (vec![0xaa, 2], None),
            (vec![0xaa, 1], Some(vec![7])),
        ]
    );
}

#[tokio::test]
async fn code_32029_is_rate_limited_and_retryable() {
    let node = node_at_head().await;
    node.script("chain_getBlockHash", [error(-32029, "Too Many Requests")]);
    let source = source_at_head(&node).await;

    let err = source.block_ref(HEAD).await.unwrap_err();

    assert_eq!(
        err.to_string(),
        "chain_getBlockHash at block 9699400: the node limited the request rate with code -32029"
    );
    assert_eq!(variant(&err), "RateLimited");
    assert_eq!(err.disposition(), Disposition::Retry);
    assert_eq!(methods(&node.take_requests()), ["chain_getBlockHash"]);
}

#[tokio::test]
async fn code_32603_is_a_server_error_and_retryable() {
    let node = node_at_head().await;
    node.script("chain_getBlockHash", [error(-32603, "Internal error")]);
    let source = source_at_head(&node).await;

    let err = source.block_ref(HEAD).await.unwrap_err();

    assert_eq!(
        err.to_string(),
        "chain_getBlockHash at block 9699400 failed on the node with code -32603: Internal error"
    );
    assert_eq!(variant(&err), "ServerError");
    assert_eq!(err.disposition(), Disposition::Retry);
    assert_eq!(methods(&node.take_requests()), ["chain_getBlockHash"]);
}

#[tokio::test]
async fn state_already_discarded_is_state_pruned_and_stops_the_process() {
    let node = node_at_head().await;
    node.script("state_getStorageHash", [error(4003, DISCARDED)]);
    let source = source_at_head(&node).await;

    let err = source.code_hash(HEAD).await.unwrap_err();

    assert_eq!(
        err.to_string(),
        "state_getStorageHash at block 9699400: the node keeps no state for the block, and \
         answered with code 4003. Set chain.urls to an archive node"
    );
    assert_eq!(variant(&err), "StatePruned");
    assert_eq!(err.disposition(), Disposition::StopProcess);
    assert_eq!(
        methods(&node.take_requests()),
        ["chain_getBlockHash", "state_getStorageHash"]
    );
}

#[tokio::test]
async fn an_unknown_block_is_retryable_only_at_or_below_a_head_the_node_reported() {
    let node = node_at_head().await;
    node.script("state_call", [error(4003, HEADER_NOT_FOUND)]);
    let source = source(&node).await;
    let above_head = BlockRef {
        number: HEAD.next().unwrap(),
        ..head()
    };

    let before_any_head = source.runtime_api(head(), metadata_versions()).await;
    source.finalized_head().await.unwrap();
    node.take_requests();
    let at_head = source.runtime_api(head(), metadata_versions()).await;
    let requests_of_one_call = node.take_requests();
    let past_head = source.runtime_api(above_head, metadata_versions()).await;

    let before_any_head = before_any_head.unwrap_err();
    assert!(
        matches!(before_any_head, ChainError::BlockPastHead { block, .. } if block == HEAD),
        "{before_any_head:?}"
    );
    assert_eq!(before_any_head.disposition(), Disposition::StopProcess);
    let at_head = at_head.unwrap_err();
    assert!(
        matches!(at_head, ChainError::BlockNotFound { block, .. } if block == HEAD),
        "{at_head:?}"
    );
    assert_eq!(at_head.disposition(), Disposition::Retry);
    let past_head = past_head.unwrap_err();
    assert!(
        matches!(past_head, ChainError::BlockPastHead { block, .. } if block == above_head.number),
        "{past_head:?}"
    );
    assert_eq!(
        requests_of_one_call,
        [request(
            "state_call",
            json!(["Metadata_metadata_versions", "0x", hash(HEAD_HASH)])
        )]
    );
}

#[tokio::test]
async fn a_null_header_for_the_finalized_hash_is_head_not_found_and_retryable() {
    let node = node_at_head().await;
    node.answer("chain_getHeader", Value::Null);
    let source = source(&node).await;

    let err = source.finalized_head().await.unwrap_err();

    assert!(matches!(err, ChainError::HeadNotFound { .. }), "{err:?}");
    assert_eq!(err.disposition(), Disposition::Retry);
    assert_eq!(
        methods(&node.take_requests()),
        ["chain_getFinalizedHead", "chain_getHeader"]
    );
}

#[tokio::test]
async fn an_unknown_block_answer_about_the_finalized_head_is_head_not_found() {
    let node = node_at_head().await;
    node.script("chain_getHeader", [error(4003, HEADER_NOT_FOUND)]);
    let source = source(&node).await;

    let err = source.finalized_head().await.unwrap_err();

    assert!(matches!(err, ChainError::HeadNotFound { .. }), "{err:?}");
    assert_eq!(err.disposition(), Disposition::Retry);
}

/// Makes one call about `HEAD` on a node that reported `HEAD` as finalized and answers `null`
/// to `method`. Returns the error and the requests of the call.
async fn null_answer<T: std::fmt::Debug>(
    method: &'static str,
    call: impl AsyncFn(&SubxtSource) -> Result<T, ChainError>,
) -> (ChainError, Vec<Request>) {
    let node = node_at_head().await;
    let source = source_at_head(&node).await;
    node.answer(method, Value::Null);

    let err = call(&source).await.unwrap_err();

    (err, node.take_requests())
}

fn assert_retryable_at_the_head(err: &ChainError) {
    assert!(
        matches!(err, ChainError::BlockNotFound { block, .. } if *block == HEAD),
        "{err:?}"
    );
    assert_eq!(err.disposition(), Disposition::Retry);
}

#[tokio::test]
async fn a_null_block_hash_at_a_head_the_node_reported_is_retryable() {
    let (err, requests) = null_answer("chain_getBlockHash", async |source| {
        source.block_ref(HEAD).await
    })
    .await;

    assert_retryable_at_the_head(&err);
    assert_eq!(methods(&requests), ["chain_getBlockHash"]);
}

#[tokio::test]
async fn a_null_header_for_a_numbered_block_at_a_head_the_node_reported_is_retryable() {
    let (err, requests) = null_answer("chain_getHeader", async |source| {
        source.block_ref(HEAD).await
    })
    .await;

    assert_retryable_at_the_head(&err);
    assert_eq!(
        methods(&requests),
        ["chain_getBlockHash", "chain_getHeader"]
    );
}

#[tokio::test]
async fn a_null_code_hash_at_a_head_the_node_reported_is_retryable() {
    let (err, requests) = null_answer("state_getStorageHash", async |source| {
        source.code_hash(HEAD).await
    })
    .await;

    assert_retryable_at_the_head(&err);
    assert_eq!(
        requests,
        [
            request("chain_getBlockHash", json!([HEAD.get()])),
            request(
                "state_getStorageHash",
                json!(["0x3a636f6465", hash(HEAD_HASH)])
            ),
        ]
    );
}

const FORK_HASH: u8 = 0x66;
const LAGGING_HASH: u8 = 0x0b;

/// A node whose finalized head is 5 blocks below `HEAD`, and which answers `chain_getBlockHash`
/// for any number with the hash of a block on its best chain.
fn lag_five_blocks(node: &Node) -> BlockNumber {
    let lagging = BlockNumber::new(HEAD.get() - 5);
    report_head(node, lagging, LAGGING_HASH);
    node.answer("chain_getBlockHash", json!(hash(FORK_HASH)));

    lagging
}

fn serve_lagging_specs(node: &Node) {
    node.script(
        "state_getRuntimeVersion",
        [runtime_version(501), runtime_version(501)],
    );
}

#[tokio::test]
async fn a_hash_from_a_node_whose_finalized_head_is_below_the_block_is_not_trusted() {
    let node = node_at_head().await;
    let source = with_seed_specs(source_at_head(&node).await);
    let lagging = lag_five_blocks(&node);
    let below_the_first_head = BlockNumber::new(HEAD.get() - 2);
    serve_lagging_specs(&node);
    let polled = source.finalized_head().await.unwrap();
    node.take_requests();

    let err = source.block_ref(below_the_first_head).await.unwrap_err();

    assert_eq!(polled.number, lagging);
    assert!(
        matches!(err, ChainError::BlockNotFinalized { block, .. } if block == below_the_first_head),
        "{err:?}"
    );
    assert_eq!(
        err.to_string(),
        "chain_getBlockHash at block 9699398: the node has not finalized the block, which an \
         earlier answer reported as finalized"
    );
    assert_eq!(err.disposition(), Disposition::Retry);
    assert_eq!(
        methods(&node.take_requests()),
        ["chain_getFinalizedHead"],
        "the node reported the hash of the last poll again, whose header is known"
    );
    assert_eq!(node.count("chain_getBlockHash"), 0);
}

#[tokio::test]
async fn the_read_succeeds_once_the_node_reports_a_finalized_head_at_or_past_the_block() {
    let node = node_at_head().await;
    let source = with_seed_specs(source_at_head(&node).await);
    lag_five_blocks(&node);
    serve_lagging_specs(&node);
    source.finalized_head().await.unwrap();
    let block = BlockNumber::new(HEAD.get() - 2);
    let while_behind = source.block_ref(block).await;
    report_head(&node, HEAD, HEAD_HASH);
    node.answer("chain_getBlockHash", json!(hash(0x0e)));
    node.take_requests();

    let caught_up = source.block_ref(block).await.unwrap();
    let requests_once_caught_up = node.take_requests();
    let next = source.block_ref(block).await.unwrap();

    assert!(while_behind.is_err(), "{while_behind:?}");
    assert_eq!(caught_up.hash, BlockHash([0x0e; 32]));
    assert_eq!(
        requests_once_caught_up,
        [
            request("chain_getFinalizedHead", Value::Null),
            request("chain_getHeader", json!([hash(HEAD_HASH)])),
            request("chain_getBlockHash", json!([block.get()])),
        ]
    );
    assert_eq!(next, caught_up);
    assert_eq!(methods(&node.take_requests()), ["chain_getBlockHash"]);
}

#[tokio::test]
async fn a_block_at_or_below_the_reported_head_costs_one_request() {
    let node = node_at_head().await;
    let source = with_seed_specs(source_at_head(&node).await);
    let blocks = [HEAD.get(), HEAD.get() - 1, HEAD.get() - 100, 9_000_000];

    for n in blocks {
        source.block_ref(BlockNumber::new(n)).await.unwrap();
    }

    let lookups: Vec<Request> = blocks
        .iter()
        .map(|n| request("chain_getBlockHash", json!([n])))
        .collect();
    assert_eq!(node.take_requests(), lookups);
}

#[tokio::test]
async fn a_block_past_the_node_s_finalized_head_is_not_looked_up_and_stops_the_process() {
    let node = node_at_head().await;
    let source = source(&node).await;
    let past_head = HEAD.next().unwrap();

    let before_any_head = source.block_ref(past_head).await.unwrap_err();
    let requests_of_the_first_call = node.take_requests();
    let after_the_head = source.code_hash(past_head).await.unwrap_err();

    for err in [&before_any_head, &after_the_head] {
        assert!(
            matches!(err, ChainError::BlockPastHead { block, .. } if *block == past_head),
            "{err:?}"
        );
        assert_eq!(err.disposition(), Disposition::StopProcess);
    }
    assert_eq!(
        before_any_head.to_string(),
        "chain_getBlockHash at block 9699401: the block is past every finalized head the node \
         has reported"
    );
    assert_eq!(
        methods(&requests_of_the_first_call),
        ["chain_getFinalizedHead", "chain_getHeader"]
    );
    assert_eq!(node.count("chain_getBlockHash"), 0);
}

#[tokio::test]
async fn the_first_block_of_a_source_that_read_no_head_asks_for_the_head_once() {
    let node = node_at_head().await;
    let source = with_seed_specs(source(&node).await);

    source.block_ref(HEAD).await.unwrap();
    source.block_ref(HEAD.prev().unwrap()).await.unwrap();

    assert_eq!(
        methods(&node.take_requests()),
        [
            "chain_getFinalizedHead",
            "chain_getHeader",
            "chain_getBlockHash",
            "chain_getBlockHash",
        ]
    );
}

#[tokio::test]
async fn each_error_answer_has_its_variant_and_disposition() {
    use Disposition::{Retry, StopProcess};
    let cases = [
        (-32029, "Too Many Requests", "RateLimited", Retry),
        (-32004, "Too Many Requests", "RateLimited", Retry),
        (-32603, "Internal error", "ServerError", Retry),
        (-32000, "Server error", "ServerError", Retry),
        (4003, DISCARDED, "StatePruned", StopProcess),
        (4001, DISCARDED_IN_A_RANGE, "StatePruned", StopProcess),
        (-32000, DISCARDED, "StatePruned", StopProcess),
        (4003, HEADER_NOT_FOUND, "BlockNotFound", Retry),
        (4003, UNKNOWN_BLOCK_IN_A_CALL, "BlockNotFound", Retry),
        (4001, HEADER_NOT_FOUND_IN_A_RANGE, "BlockNotFound", Retry),
        (4003, RUNTIME_API_FAILED, "Unknown", StopProcess),
        (4002, "count exceeds maximum value", "Unknown", StopProcess),
        (-32601, "Method not found", "Unknown", StopProcess),
    ];
    let node = node_at_head().await;
    let source = source(&node).await;
    source.finalized_head().await.unwrap();

    for (code, message, expected, disposition) in cases {
        node.script("state_call", [error(code, message)]);
        node.take_requests();

        let err = source
            .runtime_api(head(), metadata_versions())
            .await
            .unwrap_err();

        assert_eq!(variant(&err), expected, "{code} {message}");
        assert_eq!(err.disposition(), disposition, "{code} {message}");
        assert_eq!(methods(&node.take_requests()), ["state_call"]);
    }
}

#[tokio::test]
async fn a_failing_runtime_api_names_the_call_and_the_code() {
    let node = node_at_head().await;
    node.script("state_call", [error(4003, RUNTIME_API_FAILED)]);
    let source = source_at_head(&node).await;

    let err = source
        .runtime_api(head(), metadata_versions())
        .await
        .unwrap_err();

    assert_eq!(
        err.to_string(),
        "state_call at block 9699400: unclassified node error with code 4003: Other RPC client \
         error: User error: Client error: Execution failed: Execution aborted due to trap: wasm \
         trap: wasm `unreachable` instruction executed (4003)"
    );
}

#[tokio::test]
async fn a_node_message_that_quotes_the_url_is_redacted() {
    let node = node_at_head().await;
    let quoted: &'static str = format!("upstream {} failed", node.url()).leak();
    node.script("chain_getBlockHash", [error(-32603, quoted)]);
    let source = source_at_head(&node).await;

    let err = source.block_ref(HEAD).await.unwrap_err();

    assert_eq!(
        err.to_string(),
        "chain_getBlockHash at block 9699400 failed on the node with code -32603: upstream \
         <redacted> failed"
    );
}

#[tokio::test]
async fn a_dropped_socket_is_disconnected_and_the_next_call_reconnects() {
    let node = node_at_head().await;
    node.script(
        "chain_getBlockHash",
        [Reply::Drop, Reply::Result(json!(hash(HEAD_HASH)))],
    );
    let source = with_seed_specs(source_at_head(&node).await);

    let err = source.block_ref(HEAD).await.unwrap_err();
    let requests_of_the_failed_call = node.take_requests();
    let again = source.block_ref(HEAD).await;

    assert!(matches!(err, ChainError::Disconnected { .. }), "{err:?}");
    assert_eq!(err.disposition(), Disposition::Retry);
    assert_eq!(
        methods(&requests_of_the_failed_call),
        ["chain_getBlockHash"]
    );
    assert_eq!(again.unwrap().hash, BlockHash([HEAD_HASH; 32]));
    assert_eq!(node.count("chain_getBlockHash"), 2);
}

/// A lost connection can come back to another node behind the URL, one whose finalized head is
/// lower. The head the source read before no longer vouches for a block, so it asks again.
#[tokio::test]
async fn after_a_lost_connection_a_block_waits_for_a_head_the_new_node_reports() {
    let node = node_at_head().await;
    node.script("chain_getBlockHash", [Reply::Drop]);
    let source = with_seed_specs(source_at_head(&node).await);
    let lost = source.block_ref(HEAD).await.unwrap_err();
    lag_five_blocks(&node);
    serve_lagging_specs(&node);
    node.take_requests();
    let below_the_first_head = BlockNumber::new(HEAD.get() - 2);

    let err = source.block_ref(below_the_first_head).await.unwrap_err();

    assert!(matches!(lost, ChainError::Disconnected { .. }), "{lost:?}");
    assert!(
        matches!(err, ChainError::BlockNotFinalized { block, .. } if block == below_the_first_head),
        "{err:?}"
    );
    assert_eq!(
        methods(&node.take_requests()),
        ["chain_getFinalizedHead", "chain_getHeader"]
    );
}

const OLD_CODE: u8 = 0xc1;
const NEW_CODE: u8 = 0xc2;

fn chain(source: SubxtSource) -> Chain<SubxtSource> {
    Chain::new(source, RpcLimits::default(), CancellationToken::new())
}

/// A spec table whose last row is spec 501, far below `HEAD`.
fn table_at_501() -> VersionTable {
    VersionTable::parse("spec,first_block\n499,9679903\n501,9693957\n").unwrap()
}

/// The block numbers of the `chain_getBlockHash` requests, in order.
fn looked_up(requests: &[Request]) -> Vec<u64> {
    requests
        .iter()
        .filter(|r| r.method == "chain_getBlockHash")
        .map(|r| r.params.get(0).and_then(Value::as_u64).unwrap())
        .collect()
}

#[tokio::test]
async fn a_head_whose_spec_the_table_expects_costs_the_four_requests_of_the_head() {
    let node = node_at_head().await;
    let chain = chain(source(&node).await);
    let mut table = table_at_501();
    table.add(SpecVersion::new(502), HEAD).unwrap();

    let at = chain.finalized_head().await.unwrap();
    let upgrades = chain.upgrades_to(&table, HEAD.prev(), at).await.unwrap();

    assert_eq!(upgrades, []);
    assert_eq!(
        methods(&node.take_requests()),
        [
            "chain_getFinalizedHead",
            "chain_getHeader",
            "state_getRuntimeVersion",
            "state_getRuntimeVersion",
        ]
    );
}

#[tokio::test]
async fn an_upgrade_since_the_last_head_is_searched_with_requests_only_between_the_two() {
    let node = node_at_head().await;
    let code = |byte| Reply::Result(json!(hash(byte)));
    node.script(
        "state_getRuntimeVersion",
        [
            runtime_version(502),
            runtime_version(502),
            runtime_version(501),
            runtime_version(502),
        ],
    );
    node.script(
        "state_getStorageHash",
        [NEW_CODE, OLD_CODE, OLD_CODE, NEW_CODE, NEW_CODE, NEW_CODE].map(code),
    );
    let chain = chain(source(&node).await);
    let last_head = BlockNumber::new(HEAD.get() - 3);
    let upgrade = BlockNumber::new(HEAD.get() - 1);

    let at = chain.finalized_head().await.unwrap();
    node.take_requests();
    let upgrades = chain
        .upgrades_to(&table_at_501(), Some(last_head), at)
        .await;

    assert_eq!(upgrades.unwrap(), [(upgrade, SpecVersion::new(502))]);
    let requests = node.take_requests();
    let (head, last) = (u64::from(HEAD.get()), u64::from(last_head.get()));
    assert_eq!(
        looked_up(&requests),
        [
            head,
            last,
            head - 2,
            head - 1,
            head - 2,
            head - 1,
            head,
            head - 1
        ]
    );
    assert_eq!(requests.len(), 16, "a block hash and one state read each");
    assert_eq!(node.count("chain_getFinalizedHead"), 1);
}

#[tokio::test]
async fn a_search_that_needs_state_a_pruning_node_dropped_is_state_pruned_at_that_block() {
    let node = node_at_head().await;
    node.script(
        "state_getStorageHash",
        [Reply::Result(json!(hash(NEW_CODE))), error(4003, DISCARDED)],
    );
    let chain = chain(source(&node).await);

    let at = chain.finalized_head().await.unwrap();
    let err = chain
        .upgrades_to(&table_at_501(), None, at)
        .await
        .unwrap_err();

    assert_eq!(
        err.to_string(),
        "state_getStorageHash at block 9693957: the node keeps no state for the block, and \
         answered with code 4003. Set chain.urls to an archive node"
    );
    assert_eq!(err.disposition(), Disposition::StopProcess);
    assert_eq!(node.count("state_getStorageHash"), 2);
}

#[tokio::test]
async fn a_window_search_on_a_node_that_dropped_the_state_is_state_pruned_at_the_probed_block() {
    let node = node_at_head().await;
    node.script("state_call", [error(4003, DISCARDED)]);
    let chain = chain(with_seed_specs(source_at_head(&node).await));
    let head = BlockState {
        at: head(),
        ts: Timestamp(Default::default()),
    };
    let a_day = Duration::from_secs(86_400);

    let err = chain
        .first_block_of_window(head, a_day, BlockNumber::new(0))
        .await
        .unwrap_err();

    assert_eq!(
        err.to_string(),
        "state_call at block 9692199: the node keeps no state for the block, and answered with \
         code 4003. Set chain.urls to an archive node"
    );
    assert_eq!(variant(&err), "StatePruned");
    assert_eq!(err.disposition(), Disposition::StopProcess);
    assert_eq!(
        looked_up(&node.take_requests()),
        [9_692_200, 9_692_199],
        "the first probe, a day of 12 s blocks below the head, and its parent"
    );
}

/// The `bt_rpc_requests_total` counts under `worker` with outcome `ok`, by method. A snapshot
/// resets every counter, so it is taken once.
fn requests_counted(snapshotter: &Snapshotter, worker: &str) -> Vec<(String, u64)> {
    let mut counted: Vec<(String, u64)> = snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .filter_map(|(key, _, _, value)| {
            let key = key.key();
            let labels: Vec<_> = key.labels().map(|l| (l.key(), l.value())).collect();
            let wanted = [("worker", worker), ("outcome", "ok")];
            let found =
                key.name() == "bt_rpc_requests_total" && wanted.iter().all(|w| labels.contains(w));
            let method = labels.iter().find(|(k, _)| *k == "method")?.1.to_owned();
            match (found, value) {
                (true, DebugValue::Counter(n)) => Some((method, n)),
                _ => None,
            }
        })
        .collect();
    counted.sort();
    counted
}

/// A call of four requests takes four tokens of the rate cap, so the cap bounds the requests a
/// node receives, and each request is counted under its own method.
#[tokio::test]
async fn the_rate_cap_and_the_request_metric_count_each_request_of_a_call() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _local = metrics::set_default_local_recorder(&recorder);
    let node = node_at_head().await;
    let per_second = 20;
    let limits = RpcLimits {
        rate: Arc::new(TokenBucket::new(NonZeroU32::new(per_second).unwrap())),
        ..RpcLimits::default()
    };
    let chain =
        Chain::new(source(&node).await, limits, CancellationToken::new()).for_worker("prices");
    node.take_requests();
    let started = std::time::Instant::now();

    for _ in 0..3 {
        chain.block_ref(HEAD).await.unwrap();
    }

    let elapsed = started.elapsed();
    let sent = node.take_requests();
    assert_eq!(sent.len(), 14);
    let at_the_cap = Duration::from_secs_f64(f64::from(per_second).recip()) * 13;
    assert!(
        elapsed >= at_the_cap,
        "{} requests in {elapsed:?}, faster than {per_second} a second",
        sent.len()
    );
    assert_eq!(chain.calls(), 14);
    let by_method = [
        ("chain_getBlockHash", 3),
        ("chain_getFinalizedHead", 1),
        ("chain_getHeader", 4),
        ("state_getRuntimeVersion", 6),
    ]
    .map(|(method, n)| (method.to_owned(), n));
    assert_eq!(requests_counted(&snapshotter, "prices"), by_method);
}

/// A poll whose finalized hash is the one the last poll read asks for nothing more. A new hash
/// costs the header and the two specs again.
#[tokio::test]
async fn a_poll_that_finds_the_same_finalized_hash_sends_one_request() {
    let node = node_at_head().await;
    let source = source(&node).await;
    let first = source.finalized_head().await.unwrap();
    node.take_requests();

    let again = source.finalized_head().await.unwrap();
    let same_head = node.take_requests();
    let next = BlockNumber::new(HEAD.get() + 1);
    report_head(&node, next, 0x12);
    node.script(
        "state_getRuntimeVersion",
        [runtime_version(502), runtime_version(502)],
    );
    let moved = source.finalized_head().await.unwrap();
    let new_head = node.take_requests();

    assert_eq!((first, again), (head(), head()));
    assert_eq!(methods(&same_head), ["chain_getFinalizedHead"]);
    assert_eq!(moved.number, next);
    assert_eq!(moved.hash, BlockHash([0x12; 32]));
    assert_eq!(
        methods(&new_head),
        [
            "chain_getFinalizedHead",
            "chain_getHeader",
            "state_getRuntimeVersion",
            "state_getRuntimeVersion",
        ]
    );
}

/// A spec table that lacks the head's upgrade labels the head with the spec before it. The
/// node's state at the head runs the new spec, so its metadata must not be filed under the old
/// one, in the cache or in what the run stores.
#[tokio::test]
async fn metadata_at_a_block_the_table_labels_with_an_older_spec_is_refused() {
    use subxt::ext::codec::Encode;
    let node = node_at_head().await;
    let metadata = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/metadata/490.scale"),
    )
    .unwrap();
    let call_result = |bytes: Vec<u8>| Reply::Result(json!(format!("0x{}", hex::encode(bytes))));
    node.script(
        "state_call",
        [
            call_result(vec![14_u32, 15].encode()),
            call_result(Some(metadata).encode()),
        ],
    );
    let table = Arc::new(RwLock::new(table_at_501()));
    let source = source_at_head(&node).await.with_specs(table);
    let (runtimes, mut fetched) = Runtimes::default().report_fetched();
    let chain = chain(source).with_runtimes(runtimes.clone());
    let at = chain.block_ref(HEAD).await.unwrap();

    let refused = chain.metadata(at, Decodes::RuntimeApi).await.unwrap_err();

    assert_eq!(at.spec.state, SpecVersion::new(501));
    assert_eq!(
        refused.to_string(),
        "the metadata of spec 501 was to be fetched at block 9699400, whose state runs spec 502"
    );
    assert_eq!(refused.disposition(), Disposition::StopProcess);
    assert_eq!(runtimes.decoded(), []);
    assert!(fetched.try_recv().is_err(), "no metadata goes to the store");
}
