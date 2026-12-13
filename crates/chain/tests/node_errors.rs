#![allow(clippy::unwrap_used)]
//! The `ChainError` each answer of a JSON-RPC server becomes.
//!
//! The error messages are written by hand after the answers that finding B1 of
//! `docs/improvements.md` quotes. No answer of a real node was recorded.

mod jsonrpc;
mod node;

use bt_chain::{BlockSource, ChainError, StorageQuery, SubxtSource};
use bt_domain::{BlockHash, BlockRef, Disposition, HasDisposition};
use jsonrpc::{Node, Reply, Request};
use node::*;
use serde_json::{Value, json};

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
        .storage(&gate(), head(), StorageQuery::Keys(keys))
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
        .storage(&gate(), head(), StorageQuery::Keys(vec![vec![0xaa, 1]]))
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
        .storage(&gate(), head(), StorageQuery::Keys(keys))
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

    let err = source.block_ref(&gate(), HEAD).await.unwrap_err();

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

    let err = source.block_ref(&gate(), HEAD).await.unwrap_err();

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

    let err = source.code_hash(&gate(), HEAD).await.unwrap_err();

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

    let before_any_head = source
        .runtime_api(&gate(), head(), metadata_versions())
        .await;
    source.finalized_head(&gate()).await.unwrap();
    node.take_requests();
    let at_head = source
        .runtime_api(&gate(), head(), metadata_versions())
        .await;
    let requests_of_one_call = node.take_requests();
    let past_head = source
        .runtime_api(&gate(), above_head, metadata_versions())
        .await;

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

    let err = source.finalized_head(&gate()).await.unwrap_err();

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

    let err = source.finalized_head(&gate()).await.unwrap_err();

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
        source.block_ref(&gate(), HEAD).await
    })
    .await;

    assert_retryable_at_the_head(&err);
    assert_eq!(methods(&requests), ["chain_getBlockHash"]);
}

#[tokio::test]
async fn a_null_header_for_a_numbered_block_at_a_head_the_node_reported_is_retryable() {
    let (err, requests) = null_answer("chain_getHeader", async |source| {
        source.block_ref(&gate(), HEAD).await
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
        source.code_hash(&gate(), HEAD).await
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
    source.finalized_head(&gate()).await.unwrap();

    for (code, message, expected, disposition) in cases {
        node.script("state_call", [error(code, message)]);
        node.take_requests();

        let err = source
            .runtime_api(&gate(), head(), metadata_versions())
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
        .runtime_api(&gate(), head(), metadata_versions())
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

    let err = source.block_ref(&gate(), HEAD).await.unwrap_err();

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

    let err = source.block_ref(&gate(), HEAD).await.unwrap_err();
    let requests_of_the_failed_call = node.take_requests();
    let again = source.block_ref(&gate(), HEAD).await;

    assert!(matches!(err, ChainError::Disconnected { .. }), "{err:?}");
    assert_eq!(err.disposition(), Disposition::Retry);
    assert_eq!(
        methods(&requests_of_the_failed_call),
        ["chain_getBlockHash"]
    );
    assert_eq!(again.unwrap().hash, BlockHash([HEAD_HASH; 32]));
    assert_eq!(node.count("chain_getBlockHash"), 2);
}
