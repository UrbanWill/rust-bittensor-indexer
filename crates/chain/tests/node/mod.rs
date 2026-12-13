//! What the node tests share: a node scripted to serve one finalized head, and sources and
//! chains over it.
#![allow(dead_code, reason = "each test binary uses some of these helpers")]

use crate::jsonrpc::{Node, Reply, Request};
use bt_chain::{
    BlockSource, Chain, ChainError, Gate, RpcLimits, RuntimeCall, SubxtSource, VersionTable,
    connect,
};
use bt_domain::{BlockHash, BlockNumber, BlockRef, SpecAt, SpecVersion};
use serde_json::{Value, json};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(crate) const HEAD: BlockNumber = BlockNumber::new(9_699_400);
pub(crate) const HEAD_HASH: u8 = 0x11;
pub(crate) const PARENT_HASH: u8 = 0x10;
pub(crate) const DISCARDED: &str = "Client error: UnknownBlock: State already discarded for \
    0x1111111111111111111111111111111111111111111111111111111111111111";
pub(crate) const DISCARDED_IN_A_RANGE: &str = "Invalid block range: UnknownBlock: State already discarded for \
    0x1111111111111111111111111111111111111111111111111111111111111111";
pub(crate) const HEADER_NOT_FOUND: &str = "Client error: UnknownBlock: Header was not found in the database: \
    0x1111111111111111111111111111111111111111111111111111111111111111";
pub(crate) const HEADER_NOT_FOUND_IN_A_RANGE: &str = "Invalid block range: UnknownBlock: Header was not found \
    in the database: 0x1111111111111111111111111111111111111111111111111111111111111111";
pub(crate) const UNKNOWN_BLOCK_IN_A_CALL: &str = "Client error: Api called for an unknown Block: Header was not \
    found in the database: 0x1111111111111111111111111111111111111111111111111111111111111111";
pub(crate) const RUNTIME_API_FAILED: &str = "Client error: Execution failed: Execution aborted due to trap: \
    wasm trap: wasm `unreachable` instruction executed";

pub(crate) fn hash(byte: u8) -> String {
    format!("0x{}", format!("{byte:02x}").repeat(32))
}

pub(crate) fn header(number: BlockNumber, parent: u8) -> Value {
    json!({
        "parentHash": hash(parent),
        "number": format!("{:#x}", number.get()),
        "stateRoot": hash(0),
        "extrinsicsRoot": hash(0),
        "digest": {"logs": []},
    })
}

pub(crate) fn runtime_version(spec: u32) -> Reply {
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

pub(crate) fn error(code: i32, message: &'static str) -> Reply {
    Reply::Error { code, message }
}

pub(crate) fn request(method: &str, params: Value) -> Request {
    Request {
        method: method.to_owned(),
        params,
    }
}

pub(crate) fn methods(requests: &[Request]) -> Vec<&str> {
    requests.iter().map(|r| r.method.as_str()).collect()
}

pub(crate) fn metadata_versions() -> RuntimeCall {
    RuntimeCall {
        name: "Metadata_metadata_versions".to_owned(),
        args: vec![],
    }
}

pub(crate) fn variant(err: &ChainError) -> &'static str {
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
pub(crate) fn head() -> BlockRef {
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
pub(crate) fn serve_head(node: &Node) {
    node.answer("chain_getFinalizedHead", json!(hash(HEAD_HASH)));
    node.answer("chain_getBlockHash", json!(hash(HEAD_HASH)));
    node.answer("chain_getHeader", header(HEAD, PARENT_HASH));
    node.script(
        "state_getRuntimeVersion",
        [runtime_version(501), runtime_version(502)],
    );
}

pub(crate) async fn node_at_head() -> Node {
    let node = Node::start().await;
    serve_head(&node);

    node
}

pub(crate) async fn source(node: &Node) -> SubxtSource {
    connect(&[node.url()], 0, Duration::from_secs(10))
        .await
        .unwrap()
}

/// A source over `node` that has read the node's finalized head, as the head tracker does
/// before any job reads a block. The node's requests so far are dropped.
pub(crate) async fn source_at_head(node: &Node) -> SubxtSource {
    let source = source(node).await;
    source.finalized_head(&gate()).await.unwrap();
    node.take_requests();

    source
}

/// Scripts `node` to report block `number` as its finalized head.
pub(crate) fn report_head(node: &Node, number: BlockNumber, hash_byte: u8) {
    node.answer("chain_getFinalizedHead", json!(hash(hash_byte)));
    node.answer("chain_getHeader", header(number, PARENT_HASH));
}

/// A gate under the default limits, for a call made on a source with no `Chain`.
pub(crate) fn gate() -> Gate {
    Gate::new(RpcLimits::default(), "test")
}

pub(crate) fn with_seed_specs(source: SubxtSource) -> SubxtSource {
    source.with_specs(Arc::new(RwLock::new(VersionTable::seed().unwrap())))
}

pub(crate) const FORK_HASH: u8 = 0x66;
pub(crate) const LAGGING_HASH: u8 = 0x0b;

/// A node whose finalized head is 5 blocks below `HEAD`, and which answers `chain_getBlockHash`
/// for any number with the hash of a block on its best chain.
pub(crate) fn lag_five_blocks(node: &Node) -> BlockNumber {
    let lagging = BlockNumber::new(HEAD.get() - 5);
    report_head(node, lagging, LAGGING_HASH);
    node.answer("chain_getBlockHash", json!(hash(FORK_HASH)));

    lagging
}

pub(crate) fn serve_lagging_specs(node: &Node) {
    node.script(
        "state_getRuntimeVersion",
        [runtime_version(501), runtime_version(501)],
    );
}

pub(crate) fn chain(source: SubxtSource) -> Chain<SubxtSource> {
    Chain::new(source, RpcLimits::default(), CancellationToken::new())
}

/// A spec table whose last row is spec 501, far below `HEAD`.
pub(crate) fn table_at_501() -> VersionTable {
    VersionTable::parse("spec,first_block\n499,9679903\n501,9693957\n").unwrap()
}

/// The block numbers of the `chain_getBlockHash` requests, in order.
pub(crate) fn looked_up(requests: &[Request]) -> Vec<u64> {
    requests
        .iter()
        .filter(|r| r.method == "chain_getBlockHash")
        .map(|r| r.params.get(0).and_then(Value::as_u64).unwrap())
        .collect()
}

/// The answer of a node to `state_queryStorageAt`: one change set at the head, which holds
/// `changes`.
pub(crate) fn storage_answer(changes: Value) -> Reply {
    Reply::Result(json!([{"block": hash(HEAD_HASH), "changes": changes}]))
}
