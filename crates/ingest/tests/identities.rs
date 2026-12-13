#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
//! The `identities` job over recorded blocks, into a real database.

use bt_test_support::ingest as support;

use bt_chain::{Chain, FixtureSource};
use bt_domain::{
    BlockHash, BlockNumber, BlockRef, BlockState, Declared, Identities, NetUid, SpecAt,
    SpecVersion, SubnetIdentity, Timestamp,
};
use bt_ingest::{IdentitiesJob, Job, run_range};
use bt_store::Store;
use chrono::DateTime;

const HEAD: u32 = 9_490_000;
const NEXT: u32 = 9_490_100;
const CASE: &str = "identities_head";

fn chain() -> Chain<FixtureSource> {
    support::recorded_chain(CASE)
}

async fn decoded(chain: &Chain<FixtureSource>, block: u32) -> Vec<SubnetIdentity> {
    let at = chain.block_ref(BlockNumber::new(block)).await.unwrap();
    chain
        .identities(at)
        .await
        .unwrap()
        .identities
        .into_present()
        .unwrap()
}

async fn stored(store: &Store) -> Vec<(u32, SubnetIdentity)> {
    store
        .subnet_identities()
        .await
        .unwrap()
        .into_iter()
        .map(|(block, identity)| (block.get(), identity))
        .collect()
}

fn at_block(block: u32, identities: &[SubnetIdentity]) -> Vec<(u32, SubnetIdentity)> {
    identities.iter().map(|i| (block, i.clone())).collect()
}

async fn run(chain: Chain<FixtureSource>, store: &Store, block: u32) {
    support::within(run_range(
        IdentitiesJob,
        chain,
        store,
        support::blocks(block..=block),
    ))
    .await
    .unwrap();
}

#[tokio::test]
async fn the_job_stores_the_identities_of_its_block() {
    let want = decoded(&chain(), HEAD).await;
    let store = support::test_db().await;

    run(chain(), &store, HEAD).await;

    assert_eq!(want.len(), 121);
    assert_eq!(stored(&store).await, at_block(HEAD, &want));
    let cp = store.checkpoint(IdentitiesJob::NAME).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(HEAD));
}

#[tokio::test]
async fn a_later_run_with_the_same_identities_keeps_each_updated_block() {
    let later = support::EditedFixtures::new("identities-later");
    later.edit(CASE, |state| state["block"] = NEXT.into());
    let want = decoded(&chain(), HEAD).await;
    let store = support::test_db().await;
    run(chain(), &store, HEAD).await;

    run(later.chain(&[CASE]), &store, NEXT).await;

    assert_eq!(stored(&store).await, at_block(HEAD, &want));
    let cp = store.checkpoint(IdentitiesJob::NAME).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(NEXT));
}

/// A spec that does not declare `SubnetIdentitiesV3` says nothing about the identities. It does
/// not say that every subnet lost its identity.
#[tokio::test]
async fn a_block_whose_spec_does_not_declare_the_identities_keeps_the_stored_ones() {
    const UNDECLARED: &str = "identities_before_290";
    let undeclared = support::EditedFixtures::new("identities-undeclared");
    undeclared.edit(UNDECLARED, |state| state["block"] = NEXT.into());
    let want = decoded(&chain(), HEAD).await;
    let store = support::test_db().await;
    run(chain(), &store, HEAD).await;

    run(undeclared.chain(&[UNDECLARED]), &store, NEXT).await;

    assert_eq!(want.len(), 121);
    assert_eq!(stored(&store).await, at_block(HEAD, &want));
    let cp = store.checkpoint(IdentitiesJob::NAME).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(NEXT));
}

fn block(number: u32, identities: Vec<SubnetIdentity>) -> Identities {
    Identities {
        state: BlockState {
            at: BlockRef {
                number: BlockNumber::new(number),
                hash: BlockHash([7; 32]),
                spec: SpecAt {
                    executed_by: SpecVersion::new(490),
                    state: SpecVersion::new(490),
                },
            },
            ts: Timestamp(DateTime::from_timestamp(1_762_000_000, 0).unwrap()),
        },
        identities: Declared::Present(identities),
    }
}

fn named(netuid: u16, name: &str) -> SubnetIdentity {
    SubnetIdentity {
        netuid: NetUid::new(netuid),
        name: Some(name.to_owned()),
        github_repo: None,
        contact: None,
        url: None,
        discord: None,
        description: None,
        logo_url: None,
        additional: None,
    }
}

#[tokio::test]
async fn a_batch_of_several_blocks_leaves_the_newest_set() {
    let store = support::test_db().await;
    let batch = [
        block(
            100,
            vec![named(1, "one"), named(2, "two"), named(3, "three")],
        ),
        block(200, vec![named(1, "one"), named(2, "TWO")]),
    ];

    let mut tx = store.begin().await.unwrap();
    IdentitiesJob.write(&mut tx, &batch).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(
        stored(&store).await,
        [(100, named(1, "one")), (200, named(2, "TWO"))]
    );
}
