#![allow(clippy::unwrap_used)]
//! The raw requests each `BlockSource` call sends to a JSON-RPC server, and how the rate cap
//! and the request metric count them.

mod jsonrpc;
mod node;

use bt_chain::{BlockSource, Chain, RpcLimits, StorageQuery, TokenBucket, VersionTable};
use bt_domain::{BlockHash, BlockNumber, BlockRef};
use jsonrpc::{Node, Reply};
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use node::*;
use serde_json::{Value, json};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn finalized_head_sends_four_requests() {
    let node = node_at_head().await;
    let source = source(&node).await;

    let at = source.finalized_head(&gate()).await.unwrap();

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

    let at = source.block_ref(&gate(), HEAD).await.unwrap();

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

    let at = source.block_ref(&gate(), HEAD).await.unwrap();

    assert_eq!(at, BlockRef { spec, ..head() });
    assert_eq!(methods(&node.take_requests()), ["chain_getBlockHash"]);
}

/// A page of a prefix is its keys alone, in one request. A keyed read of the page's keys gets
/// their values in another, so the next page can be listed while the values come.
#[tokio::test]
async fn a_page_of_keys_is_one_request_and_its_values_are_another() {
    let gate = gate();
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
        source.storage(&gate, head(), query)
    };

    let first = page_after(None).await.unwrap();
    let keys: Vec<Vec<u8>> = first.entries.iter().map(|(key, _)| key.clone()).collect();
    let values = source
        .storage(&gate, head(), StorageQuery::Keys(keys))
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
    let first = source.finalized_head(&gate()).await.unwrap();
    node.take_requests();

    let again = source.finalized_head(&gate()).await.unwrap();
    let same_head = node.take_requests();
    let next = BlockNumber::new(HEAD.get() + 1);
    report_head(&node, next, 0x12);
    node.script(
        "state_getRuntimeVersion",
        [runtime_version(502), runtime_version(502)],
    );
    let moved = source.finalized_head(&gate()).await.unwrap();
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
