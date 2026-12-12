#![allow(clippy::unwrap_used)]
//! The node client against a JSON-RPC server: the raw requests each `BlockSource` call sends, and
//! the `ChainError` each answer of a node becomes.
//!
//! The error messages are written by hand after the answers that finding B1 of
//! `docs/improvements.md` quotes. A test whose name starts with `pins` records a behaviour that
//! B1 changes.

mod jsonrpc;

use bt_chain::{
    BlockSource, ChainError, RuntimeCall, StorageQuery, SubxtSource, VersionTable, connect,
};
use bt_domain::{
    BlockHash, BlockNumber, BlockRef, Disposition, HasDisposition, SpecAt, SpecVersion,
};
use jsonrpc::{Node, Reply, Request};
use serde_json::{Value, json};
use std::sync::{Arc, RwLock};
use std::time::Duration;

const HEAD: BlockNumber = BlockNumber::new(9_699_400);
const HEAD_HASH: u8 = 0x11;
const PARENT_HASH: u8 = 0x10;
const DISCARDED: &str = "Client error: UnknownBlock: State already discarded for \
    0x1111111111111111111111111111111111111111111111111111111111111111";
const HEADER_NOT_FOUND: &str = "Client error: UnknownBlock: Header was not found in the database: \
    0x1111111111111111111111111111111111111111111111111111111111111111";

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

/// A node whose finalized head is `head()`.
async fn node_at_head() -> Node {
    let node = Node::start().await;
    node.answer("chain_getFinalizedHead", json!(hash(HEAD_HASH)));
    node.answer("chain_getBlockHash", json!(hash(HEAD_HASH)));
    node.answer("chain_getHeader", header(HEAD, PARENT_HASH));
    node.script(
        "state_getRuntimeVersion",
        [runtime_version(501), runtime_version(502)],
    );

    node
}

async fn source(node: &Node) -> SubxtSource {
    let client = connect(&[node.url()], 0, Duration::from_secs(10))
        .await
        .unwrap();

    SubxtSource::new(client)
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
    let source = source(&node).await;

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
    let source = with_seed_specs(source(&node).await);
    let spec = VersionTable::seed().unwrap().spec_at(HEAD).unwrap();

    let at = source.block_ref(HEAD).await.unwrap();

    assert_eq!(at, BlockRef { spec, ..head() });
    assert_eq!(methods(&node.take_requests()), ["chain_getBlockHash"]);
}

#[tokio::test]
async fn a_paged_read_sends_two_requests_for_a_page_and_one_when_no_key_is_left() {
    let node = Node::start().await;
    let changes =
        |changes: Value| Reply::Result(json!([{"block": hash(HEAD_HASH), "changes": changes}]));
    node.script(
        "state_getKeysPaged",
        [
            Reply::Result(json!(["0xaa01", "0xaa02"])),
            Reply::Result(json!(["0xaa03"])),
            Reply::Result(json!([])),
        ],
    );
    node.script(
        "state_queryStorageAt",
        [
            changes(json!([["0xaa01", "0x07"], ["0xaa02", null]])),
            changes(json!([["0xaa03", "0x09"]])),
        ],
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
    let second = page_after(Some(vec![0xaa, 2])).await.unwrap();
    let third = page_after(Some(vec![0xaa, 3])).await.unwrap();

    assert_eq!(
        first.entries,
        [(vec![0xaa, 1], Some(vec![7])), (vec![0xaa, 2], None)]
    );
    assert_eq!(second.entries, [(vec![0xaa, 3], Some(vec![9]))]);
    assert!(third.entries.is_empty());
    let at = hash(HEAD_HASH);
    assert_eq!(
        node.take_requests(),
        [
            request("state_getKeysPaged", json!(["0xaa", 2, null, at])),
            request("state_queryStorageAt", json!([["0xaa01", "0xaa02"], at])),
            request("state_getKeysPaged", json!(["0xaa", 2, "0xaa02", at])),
            request("state_queryStorageAt", json!([["0xaa03"], at])),
            request("state_getKeysPaged", json!(["0xaa", 2, "0xaa03", at])),
        ]
    );
}

#[tokio::test]
async fn code_32029_is_rate_limited_and_retryable() {
    let node = Node::start().await;
    node.script("chain_getBlockHash", [error(-32029, "Too Many Requests")]);
    let source = source(&node).await;

    let err = source.block_ref(HEAD).await.unwrap_err();

    assert!(matches!(err, ChainError::RateLimited(_)), "{err:?}");
    assert_eq!(err.disposition(), Disposition::Retry);
    assert_eq!(methods(&node.take_requests()), ["chain_getBlockHash"]);
}

#[tokio::test]
async fn pins_code_32603_as_unknown_which_stops_the_process() {
    let node = Node::start().await;
    node.script("chain_getBlockHash", [error(-32603, "Internal error")]);
    let source = source(&node).await;

    let err = source.block_ref(HEAD).await.unwrap_err();

    assert!(matches!(err, ChainError::Unknown(_)), "{err:?}");
    assert_eq!(err.disposition(), Disposition::StopProcess);
    assert_eq!(methods(&node.take_requests()), ["chain_getBlockHash"]);
}

#[tokio::test]
async fn pins_state_already_discarded_as_unknown_which_stops_the_process() {
    let node = node_at_head().await;
    node.script("state_getStorageHash", [error(4003, DISCARDED)]);
    let source = source(&node).await;

    let err = source.code_hash(HEAD).await.unwrap_err();

    assert!(matches!(err, ChainError::Unknown(_)), "{err:?}");
    assert_eq!(err.disposition(), Disposition::StopProcess);
    assert_eq!(
        methods(&node.take_requests()),
        ["chain_getBlockHash", "state_getStorageHash"]
    );
}

#[tokio::test]
async fn pins_an_unknown_block_answer_as_unknown_which_stops_the_process() {
    let node = Node::start().await;
    node.script("state_call", [error(4003, HEADER_NOT_FOUND)]);
    let source = source(&node).await;
    let call = RuntimeCall {
        name: "Metadata_metadata_versions".to_owned(),
        args: vec![],
    };

    let err = source.runtime_api(head(), call).await.unwrap_err();

    assert!(matches!(err, ChainError::Unknown(_)), "{err:?}");
    assert_eq!(err.disposition(), Disposition::StopProcess);
    assert_eq!(
        node.take_requests(),
        [request(
            "state_call",
            json!(["Metadata_metadata_versions", "0x", hash(HEAD_HASH)])
        )]
    );
}

#[tokio::test]
async fn pins_a_null_header_for_the_finalized_hash_as_unknown_which_stops_the_process() {
    let node = node_at_head().await;
    node.answer("chain_getHeader", Value::Null);
    let source = source(&node).await;

    let err = source.finalized_head().await.unwrap_err();

    assert!(matches!(err, ChainError::Unknown(_)), "{err:?}");
    assert_eq!(err.disposition(), Disposition::StopProcess);
    assert_eq!(
        methods(&node.take_requests()),
        ["chain_getFinalizedHead", "chain_getHeader"]
    );
}

#[tokio::test]
async fn pins_a_null_header_for_a_numbered_block_as_retryable_with_no_head_seen() {
    let node = node_at_head().await;
    node.answer("chain_getHeader", Value::Null);
    let source = source(&node).await;

    let err = source.block_ref(HEAD).await.unwrap_err();

    assert!(
        matches!(err, ChainError::BlockNotFound(n) if n == HEAD),
        "{err:?}"
    );
    assert_eq!(err.disposition(), Disposition::Retry);
    assert_eq!(
        methods(&node.take_requests()),
        ["chain_getBlockHash", "chain_getHeader"]
    );
}

#[tokio::test]
async fn pins_a_null_block_hash_as_retryable_with_no_head_seen() {
    let node = Node::start().await;
    node.answer("chain_getBlockHash", Value::Null);
    let source = source(&node).await;

    let err = source.block_ref(HEAD).await.unwrap_err();

    assert!(
        matches!(err, ChainError::BlockNotFound(n) if n == HEAD),
        "{err:?}"
    );
    assert_eq!(err.disposition(), Disposition::Retry);
    assert_eq!(methods(&node.take_requests()), ["chain_getBlockHash"]);
}

#[tokio::test]
async fn pins_a_null_code_hash_as_unknown_which_stops_the_process() {
    let node = node_at_head().await;
    node.answer("state_getStorageHash", Value::Null);
    let source = source(&node).await;

    let err = source.code_hash(HEAD).await.unwrap_err();

    assert!(matches!(err, ChainError::Unknown(_)), "{err:?}");
    assert_eq!(err.disposition(), Disposition::StopProcess);
    assert_eq!(
        node.take_requests(),
        [
            request("chain_getBlockHash", json!([HEAD.get()])),
            request(
                "state_getStorageHash",
                json!(["0x3a636f6465", hash(HEAD_HASH)])
            ),
        ]
    );
}

#[tokio::test]
async fn a_dropped_socket_is_disconnected_and_the_next_call_reconnects() {
    let node = Node::start().await;
    node.script(
        "chain_getBlockHash",
        [Reply::Drop, Reply::Result(json!(hash(HEAD_HASH)))],
    );
    let source = with_seed_specs(source(&node).await);

    let err = source.block_ref(HEAD).await.unwrap_err();
    let requests_of_the_failed_call = node.take_requests();
    let again = source.block_ref(HEAD).await;

    assert!(matches!(err, ChainError::Disconnected(_)), "{err:?}");
    assert_eq!(err.disposition(), Disposition::Retry);
    assert_eq!(
        methods(&requests_of_the_failed_call),
        ["chain_getBlockHash"]
    );
    assert_eq!(again.unwrap().hash, BlockHash([HEAD_HASH; 32]));
    assert_eq!(node.count("chain_getBlockHash"), 2);
}
