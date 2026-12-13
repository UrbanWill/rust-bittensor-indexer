#![allow(clippy::unwrap_used)]
//! The `subnet` rows against a real database.

use bt_test_support::db as support;

use bt_domain::{
    BlockHash, BlockNumber, BlockRef, BlockState, Declared, Epochs, NetUid, SpecAt, SpecVersion,
    SubnetRegistration, Timestamp,
};
use bt_store::{Store, upsert_subnets};
use chrono::{DateTime, TimeZone, Utc};

/// `(netuid, registered_block, seen_block, seen_ts)`.
type Row = (i32, i32, i32, DateTime<Utc>);

/// Block `n` is at `n` seconds.
fn secs(n: u32) -> DateTime<Utc> {
    Utc.timestamp_opt(i64::from(n), 0).unwrap()
}

/// What block `number` reports: each `(netuid, registered_block)`.
fn block(number: u32, registrations: &[(u16, u32)]) -> Epochs {
    Epochs {
        state: BlockState {
            at: BlockRef {
                number: BlockNumber::new(number),
                hash: BlockHash([7; 32]),
                spec: SpecAt {
                    executed_by: SpecVersion::new(475),
                    state: SpecVersion::new(475),
                },
            },
            ts: Timestamp(secs(number)),
        },
        ran_epoch: Declared::Present(vec![]),
        dividends: vec![],
        registrations: Declared::Present(
            registrations
                .iter()
                .map(|&(netuid, registered_block)| SubnetRegistration {
                    netuid: NetUid::new(netuid),
                    registered_block: BlockNumber::new(registered_block),
                })
                .collect(),
        ),
    }
}

async fn write(store: &Store, batch: &[Epochs]) {
    let mut tx = store.begin().await.unwrap();
    upsert_subnets(&mut tx, batch).await.unwrap();
    tx.commit().await.unwrap();
}

async fn rows(store: &Store) -> Vec<Row> {
    let mut tx = store.begin().await.unwrap();
    sqlx::query_as(
        "SELECT netuid, registered_block, seen_block, seen_ts FROM subnet ORDER BY netuid",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_registration_is_stored_with_the_first_block_that_reported_it() {
    let (store, _) = support::migrated().await;

    write(
        &store,
        &[
            block(500, &[(1, 100), (2, 499)]),
            block(501, &[(1, 100), (2, 499), (3, 501)]),
        ],
    )
    .await;

    assert_eq!(
        rows(&store).await,
        [
            (1, 100, 500, secs(500)),
            (2, 499, 500, secs(500)),
            (3, 501, 501, secs(501)),
        ]
    );
}

#[tokio::test]
async fn a_netuid_registered_again_moves_its_row_forward() {
    let (store, _) = support::migrated().await;
    write(&store, &[block(500, &[(1, 100), (2, 200)])]).await;

    write(&store, &[block(600, &[(1, 100)]), block(601, &[(1, 601)])]).await;

    assert_eq!(
        rows(&store).await,
        [(1, 601, 601, secs(601)), (2, 200, 500, secs(500))]
    );
}

#[tokio::test]
async fn one_batch_with_two_registrations_of_a_netuid_keeps_the_later() {
    let (store, _) = support::migrated().await;

    write(
        &store,
        &[
            block(700, &[(1, 100)]),
            block(701, &[(1, 701)]),
            block(702, &[(1, 701)]),
        ],
    )
    .await;

    assert_eq!(rows(&store).await, [(1, 701, 701, secs(701))]);
}

#[tokio::test]
async fn a_replayed_or_older_batch_changes_nothing() {
    let (store, _) = support::migrated().await;
    let newest = [block(601, &[(1, 601)])];
    write(&store, &newest).await;

    write(&store, &newest).await;
    write(&store, &[block(602, &[(1, 601)])]).await;
    write(&store, &[block(600, &[(1, 100)])]).await;

    assert_eq!(rows(&store).await, [(1, 601, 601, secs(601))]);
}

#[tokio::test]
async fn an_earlier_block_that_reports_the_same_registration_lowers_the_seen_block() {
    let (store, _) = support::migrated().await;
    write(&store, &[block(500, &[(1, 100)])]).await;

    write(&store, &[block(400, &[(1, 100)])]).await;

    assert_eq!(rows(&store).await, [(1, 100, 400, secs(400))]);
}

#[tokio::test]
async fn a_block_that_reports_no_registration_keeps_every_row() {
    let (store, _) = support::migrated().await;
    write(&store, &[block(500, &[(1, 100)])]).await;

    write(&store, &[block(501, &[])]).await;

    assert_eq!(rows(&store).await, [(1, 100, 500, secs(500))]);
}
