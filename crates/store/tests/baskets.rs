#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
//! The `basket_snapshot` batch insert against a real database.

mod support;

use bigdecimal::BigDecimal;
use bt_domain::{
    BasketSnapshot, Baskets, BlockHash, BlockNumber, BlockRef, BlockState, Hotkey, Rao, SpecAt,
    SpecVersion, Timestamp,
};
use bt_store::{StoreError, insert_basket_snapshots};
use chrono::{DateTime, TimeZone, Utc};
use sqlx::{Connection, PgConnection};

type Row = (DateTime<Utc>, i32, Vec<u8>, BigDecimal, BigDecimal, i64);

fn secs(secs: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(secs, 0).unwrap()
}

fn block(number: u32, ts: DateTime<Utc>, baskets: Vec<BasketSnapshot>) -> Baskets {
    Baskets {
        state: BlockState {
            at: BlockRef {
                number: BlockNumber::new(number),
                hash: BlockHash([7; 32]),
                spec: SpecAt {
                    executed_by: SpecVersion::new(490),
                    state: SpecVersion::new(490),
                },
            },
            ts: Timestamp(ts),
        },
        baskets,
    }
}

fn basket(hotkey: u8, rate_bits: Option<i128>, shares: u64, nav_tao: u64) -> BasketSnapshot {
    BasketSnapshot {
        hotkey: Hotkey::new([hotkey; 32]),
        nav_tao: Rao::new(nav_tao),
        shares,
        rate_bits,
    }
}

fn batch() -> Vec<Baskets> {
    vec![
        block(
            9_260_500,
            secs(1_759_000_000),
            vec![
                basket(1, Some(i128::MAX), u64::MAX, 11),
                basket(2, Some(-5_000_000_000_000_000_000), 21, 0),
            ],
        ),
        block(9_261_000, secs(1_759_006_000), vec![]),
        block(
            9_261_500,
            secs(1_759_012_000),
            vec![basket(1, Some(0), 41, u64::try_from(i64::MAX).unwrap())],
        ),
    ]
}

fn row(ts: i64, block: i32, hotkey: u8, rate_bits: i128, shares: u64, nav_tao: i64) -> Row {
    (
        secs(ts),
        block,
        vec![hotkey; 32],
        BigDecimal::from(rate_bits),
        BigDecimal::from(shares),
        nav_tao,
    )
}

async fn rows(url: &str) -> Result<Vec<Row>, sqlx::Error> {
    let mut conn = PgConnection::connect(url).await?;
    sqlx::query_as(
        "SELECT ts, block_number, hotkey, rate_bits, shares, nav_tao \
         FROM basket_snapshot ORDER BY hotkey, ts",
    )
    .fetch_all(&mut conn)
    .await
}

async fn insert(store: &bt_store::Store, batch: &[Baskets]) -> Result<(), StoreError> {
    let mut tx = store.begin().await?;
    insert_basket_snapshots(&mut tx, batch).await?;
    tx.commit().await?;

    Ok(())
}

fn sqlstate(err: &sqlx::Error) -> Option<String> {
    err.as_database_error()
        .and_then(|db| db.code())
        .map(|code| code.into_owned())
}

#[tokio::test]
async fn a_batch_reads_back_column_for_column_beyond_bigint() {
    let (store, url) = support::migrated().await;

    insert(&store, &batch()).await.unwrap();

    assert_eq!(
        rows(&url).await.unwrap(),
        [
            row(1_759_000_000, 9_260_500, 1, i128::MAX, u64::MAX, 11),
            row(1_759_012_000, 9_261_500, 1, 0, 41, i64::MAX),
            row(
                1_759_000_000,
                9_260_500,
                2,
                -5_000_000_000_000_000_000,
                21,
                0
            ),
        ]
    );
}

#[tokio::test]
async fn rate_bits_keep_every_digit_of_i128() {
    let (store, url) = support::migrated().await;
    let extremes = block(
        9_260_500,
        secs(1_759_000_000),
        vec![
            basket(1, Some(i128::MIN), 1, 1),
            basket(2, Some(i128::MAX), 1, 1),
        ],
    );

    insert(&store, &[extremes]).await.unwrap();

    let mut conn = PgConnection::connect(&url).await.unwrap();
    let text: Vec<String> =
        sqlx::query_scalar("SELECT rate_bits::text FROM basket_snapshot ORDER BY hotkey")
            .fetch_all(&mut conn)
            .await
            .unwrap();
    assert_eq!(text, [i128::MIN.to_string(), i128::MAX.to_string()]);
}

#[tokio::test]
async fn writing_a_batch_twice_leaves_the_same_rows() {
    let (store, url) = support::migrated().await;
    insert(&store, &batch()).await.unwrap();
    let once = rows(&url).await.unwrap();

    insert(&store, &batch()).await.unwrap();

    assert_eq!(once.len(), 3);
    assert_eq!(rows(&url).await.unwrap(), once);
}

#[tokio::test]
async fn a_basket_with_no_rate_bits_writes_no_row() {
    let (store, url) = support::migrated().await;
    let mut batch = batch();
    batch[0].baskets[1].rate_bits = None;

    insert(&store, &batch).await.unwrap();

    let hotkeys: Vec<Vec<u8>> = rows(&url)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.2)
        .collect();
    assert_eq!(hotkeys, [vec![1; 32], vec![1; 32]]);
}

#[tokio::test]
async fn a_nav_beyond_bigint_is_an_overflow_that_names_its_column() {
    let too_big = u64::try_from(i64::MAX).unwrap() + 1;
    let (store, url) = support::migrated().await;
    let mut bad = batch();
    bad[2].baskets[0].nav_tao = Rao::new(too_big);

    let err = insert(&store, &bad).await.unwrap_err();

    assert!(
        matches!(
            err,
            StoreError::Overflow { column: "basket_snapshot.nav_tao", value }
                if value == i128::from(too_big)
        ),
        "{err:?}"
    );
    assert_eq!(rows(&url).await.unwrap(), []);
}

#[tokio::test]
async fn the_table_rejects_a_null_rate_bits() {
    let (_, url) = support::migrated().await;
    let mut conn = PgConnection::connect(&url).await.unwrap();

    let err = sqlx::query(
        "INSERT INTO basket_snapshot (ts, block_number, hotkey, rate_bits, shares, nav_tao) \
         VALUES (now(), 9260500, decode(repeat('01', 32), 'hex'), NULL, 1, 1)",
    )
    .execute(&mut conn)
    .await
    .unwrap_err();

    assert_eq!(sqlstate(&err).as_deref(), Some("23502"), "{err:?}");
    assert_eq!(rows(&url).await.unwrap(), []);
}

#[tokio::test]
async fn basket_times_reads_a_time_range_with_both_of_its_ends() {
    let (store, _) = support::migrated().await;
    insert(&store, &batch()).await.unwrap();
    let at = |s: i64| Timestamp(secs(s));
    let snapshot = |hotkey: u8, s: i64| (Hotkey::new([hotkey; 32]), at(s));

    let both_times = store.basket_times(at(1_759_000_000), at(1_759_012_000));
    let the_later = store.basket_times(at(1_759_000_001), at(1_759_012_000));
    let between = store.basket_times(at(1_759_000_001), at(1_759_011_999));

    assert_eq!(
        both_times.await.unwrap(),
        [
            snapshot(1, 1_759_000_000),
            snapshot(2, 1_759_000_000),
            snapshot(1, 1_759_012_000),
        ]
    );
    assert_eq!(the_later.await.unwrap(), [snapshot(1, 1_759_012_000)]);
    assert_eq!(between.await.unwrap(), []);
}
