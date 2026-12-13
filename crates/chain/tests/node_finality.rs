#![allow(clippy::unwrap_used)]
//! The finalized head a node reports decides which blocks the source looks up.

mod jsonrpc;
mod node;

use bt_chain::{BlockSource, ChainError};
use bt_domain::{BlockHash, BlockNumber, Disposition, HasDisposition};
use jsonrpc::{Reply, Request};
use node::*;
use serde_json::{Value, json};

#[tokio::test]
async fn a_hash_from_a_node_whose_finalized_head_is_below_the_block_is_not_trusted() {
    let node = node_at_head().await;
    let source = with_seed_specs(source_at_head(&node).await);
    let lagging = lag_five_blocks(&node);
    let below_the_first_head = BlockNumber::new(HEAD.get() - 2);
    serve_lagging_specs(&node);
    let polled = source.finalized_head(&gate()).await.unwrap();
    node.take_requests();

    let err = source
        .block_ref(&gate(), below_the_first_head)
        .await
        .unwrap_err();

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
    source.finalized_head(&gate()).await.unwrap();
    let block = BlockNumber::new(HEAD.get() - 2);
    let while_behind = source.block_ref(&gate(), block).await;
    report_head(&node, HEAD, HEAD_HASH);
    node.answer("chain_getBlockHash", json!(hash(0x0e)));
    node.take_requests();

    let caught_up = source.block_ref(&gate(), block).await.unwrap();
    let requests_once_caught_up = node.take_requests();
    let next = source.block_ref(&gate(), block).await.unwrap();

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
        source
            .block_ref(&gate(), BlockNumber::new(n))
            .await
            .unwrap();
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

    let before_any_head = source.block_ref(&gate(), past_head).await.unwrap_err();
    let requests_of_the_first_call = node.take_requests();
    let after_the_head = source.code_hash(&gate(), past_head).await.unwrap_err();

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

    source.block_ref(&gate(), HEAD).await.unwrap();
    source
        .block_ref(&gate(), HEAD.prev().unwrap())
        .await
        .unwrap();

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

/// A lost connection can come back to another node behind the URL, one whose finalized head is
/// lower. The head the source read before no longer vouches for a block, so it asks again.
#[tokio::test]
async fn after_a_lost_connection_a_block_waits_for_a_head_the_new_node_reports() {
    let node = node_at_head().await;
    node.script("chain_getBlockHash", [Reply::Drop]);
    let source = with_seed_specs(source_at_head(&node).await);
    let lost = source.block_ref(&gate(), HEAD).await.unwrap_err();
    lag_five_blocks(&node);
    serve_lagging_specs(&node);
    node.take_requests();
    let below_the_first_head = BlockNumber::new(HEAD.get() - 2);

    let err = source
        .block_ref(&gate(), below_the_first_head)
        .await
        .unwrap_err();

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
