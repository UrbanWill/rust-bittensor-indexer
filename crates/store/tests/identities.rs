#![allow(clippy::unwrap_used)]
//! The `subnet_identity` sync against a real database.

use bt_test_support::db as support;

use bt_domain::{
    BlockHash, BlockNumber, BlockRef, BlockState, Declared, Identities, NetUid, SpecAt,
    SpecVersion, SubnetIdentity, Timestamp,
};
use bt_store::{IdentityChanges, Store, sync_identities};
use chrono::DateTime;

fn identities(block: u32, identities: Vec<SubnetIdentity>) -> Identities {
    Identities {
        state: BlockState {
            at: BlockRef {
                number: BlockNumber::new(block),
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
        name: Some(name.to_owned()),
        ..empty(netuid)
    }
}

fn empty(netuid: u16) -> SubnetIdentity {
    SubnetIdentity {
        netuid: NetUid::new(netuid),
        name: None,
        github_repo: None,
        contact: None,
        url: None,
        discord: None,
        description: None,
        logo_url: None,
        additional: None,
    }
}

fn full(netuid: u16) -> SubnetIdentity {
    SubnetIdentity {
        netuid: NetUid::new(netuid),
        name: Some("Ωmega ✓ 検証者".to_owned()),
        github_repo: Some("https://github.com/example/subnet".to_owned()),
        contact: Some("ops@example.org".to_owned()),
        url: Some("https://subnet.example.org".to_owned()),
        discord: Some("https://discord.gg/example".to_owned()),
        description: Some("A subnet that does one thing well.".to_owned()),
        logo_url: Some("https://subnet.example.org/logo.png".to_owned()),
        additional: Some("additional text".to_owned()),
    }
}

async fn sync(store: &Store, set: &Identities) -> IdentityChanges {
    let mut tx = store.begin().await.unwrap();
    let changes = sync_identities(&mut tx, set).await.unwrap();
    tx.commit().await.unwrap();
    changes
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

#[tokio::test]
async fn each_text_column_reads_back_as_null_and_as_a_value() {
    let (store, _) = support::migrated().await;

    sync(&store, &identities(100, vec![empty(0), full(65_535)])).await;

    assert_eq!(stored(&store).await, [(100, empty(0)), (100, full(65_535))]);
}

#[tokio::test]
async fn a_later_run_with_the_same_identities_writes_nothing_and_keeps_the_block() {
    let (store, _) = support::migrated().await;
    let set = vec![named(1, "one"), full(2)];
    sync(&store, &identities(100, set.clone())).await;

    let changes = sync(&store, &identities(200, set.clone())).await;

    assert_eq!(changes, IdentityChanges::default());
    assert_eq!(
        stored(&store).await,
        [(100, set[0].clone()), (100, full(2))]
    );
}

#[tokio::test]
async fn a_changed_field_writes_that_row_only_and_moves_only_its_block() {
    let (store, _) = support::migrated().await;
    sync(
        &store,
        &identities(
            100,
            vec![named(1, "one"), named(2, "two"), named(3, "three")],
        ),
    )
    .await;
    let changed = SubnetIdentity {
        discord: Some("https://discord.gg/two".to_owned()),
        ..named(2, "two")
    };

    let changes = sync(
        &store,
        &identities(
            200,
            vec![named(1, "one"), changed.clone(), named(3, "three")],
        ),
    )
    .await;

    assert_eq!(
        changes,
        IdentityChanges {
            upserts: vec![changed.clone()],
            deletes: vec![],
        }
    );
    assert_eq!(
        stored(&store).await,
        [
            (100, named(1, "one")),
            (200, changed),
            (100, named(3, "three"))
        ]
    );
}

#[tokio::test]
async fn a_field_that_becomes_empty_is_stored_as_null() {
    let (store, _) = support::migrated().await;
    sync(&store, &identities(100, vec![full(4)])).await;

    sync(&store, &identities(200, vec![empty(4)])).await;

    assert_eq!(stored(&store).await, [(200, empty(4))]);
}

#[tokio::test]
async fn a_subnet_that_lost_its_identity_is_deleted() {
    let (store, _) = support::migrated().await;
    sync(
        &store,
        &identities(100, vec![named(1, "one"), named(2, "two")]),
    )
    .await;

    let changes = sync(&store, &identities(200, vec![named(2, "two")])).await;

    assert_eq!(
        changes,
        IdentityChanges {
            upserts: vec![],
            deletes: vec![NetUid::new(1)],
        }
    );
    assert_eq!(stored(&store).await, [(100, named(2, "two"))]);
}

#[tokio::test]
async fn the_writer_compares_against_the_rows_of_its_own_transaction() {
    let (store, _) = support::migrated().await;
    let set = vec![named(1, "one"), named(2, "two")];
    let mut tx = store.begin().await.unwrap();

    let first = sync_identities(&mut tx, &identities(100, set.clone()))
        .await
        .unwrap();
    let second = sync_identities(&mut tx, &identities(200, set.clone()))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(first.upserts, set);
    assert_eq!(second, IdentityChanges::default());
    assert_eq!(
        stored(&store).await,
        [(100, named(1, "one")), (100, named(2, "two"))]
    );
}

#[tokio::test]
async fn nothing_is_stored_until_the_caller_commits() {
    let (store, _) = support::migrated().await;
    let mut tx = store.begin().await.unwrap();

    sync_identities(&mut tx, &identities(100, vec![named(1, "one")]))
        .await
        .unwrap();
    drop(tx);

    assert_eq!(stored(&store).await, []);
}
