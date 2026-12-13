#![allow(clippy::unwrap_used)]
//! The search for runtime upgrades, and the metadata fetch, against a JSON-RPC server.

mod jsonrpc;
mod node;

use bt_chain::{Decodes, Runtimes};
use bt_domain::{BlockNumber, BlockState, Disposition, HasDisposition, SpecVersion, Timestamp};
use jsonrpc::Reply;
use node::*;
use serde_json::json;
use std::sync::{Arc, RwLock};
use std::time::Duration;

const OLD_CODE: u8 = 0xc1;
const NEW_CODE: u8 = 0xc2;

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
