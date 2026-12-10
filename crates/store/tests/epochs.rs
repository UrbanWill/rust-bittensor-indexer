#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
//! The `epoch_dividend` batch insert against a real database.

mod support;

use bt_domain::{
    BlockHash, BlockNumber, BlockRef, BlockState, EpochDividend, Epochs, Hotkey, NetUid, SpecAt,
    SpecVersion, Timestamp,
};
use bt_store::{StoreError, insert_epoch_dividends};
use chrono::{DateTime, TimeZone, Utc};
use sqlx::{Connection, PgConnection};

type Row = (DateTime<Utc>, i32, i32, Vec<u8>, i64, i64);

fn secs(secs: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(secs, 0).unwrap()
}

fn block(number: u32, ts: DateTime<Utc>, dividends: Vec<EpochDividend>) -> Epochs {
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
            ts: Timestamp(ts),
        },
        dividends,
    }
}

fn dividend(netuid: u16, hotkey: u8, dividend: u64, stake_at_epoch: u64) -> EpochDividend {
    EpochDividend {
        netuid: NetUid::new(netuid),
        hotkey: Hotkey::new([hotkey; 32]),
        dividend,
        stake_at_epoch: Some(stake_at_epoch),
    }
}

fn batch() -> Vec<Epochs> {
    let max = u64::try_from(i64::MAX).unwrap();
    vec![
        block(
            9_260_479,
            secs(1_759_000_000),
            vec![
                dividend(1, 1, 11, 12),
                dividend(1, 2, 21, 0),
                dividend(65_535, 3, max, 31),
            ],
        ),
        block(9_260_480, secs(1_759_000_012), vec![]),
        block(
            9_260_481,
            secs(1_759_000_024),
            vec![dividend(1, 1, 41, max)],
        ),
    ]
}

fn row(ts: i64, block: i32, netuid: i32, hotkey: u8, dividend: i64, stake: i64) -> Row {
    (secs(ts), block, netuid, vec![hotkey; 32], dividend, stake)
}

async fn rows(url: &str) -> Result<Vec<Row>, sqlx::Error> {
    let mut conn = PgConnection::connect(url).await?;
    sqlx::query_as(
        "SELECT ts, block_number, netuid, hotkey, dividend, stake_at_epoch \
         FROM epoch_dividend ORDER BY netuid, hotkey, ts",
    )
    .fetch_all(&mut conn)
    .await
}

async fn execute(url: &str, sql: &str) -> Result<(), sqlx::Error> {
    let mut conn = PgConnection::connect(url).await?;
    sqlx::query(sql).execute(&mut conn).await?;

    Ok(())
}

fn sqlstate(err: &sqlx::Error) -> Option<String> {
    err.as_database_error()
        .and_then(|db| db.code())
        .map(|code| code.into_owned())
}

#[tokio::test]
async fn a_batch_reads_back_column_for_column() {
    let (store, url) = support::migrated().await;
    let mut tx = store.begin().await.unwrap();

    insert_epoch_dividends(&mut tx, &batch()).await.unwrap();
    tx.commit().await.unwrap();

    let max = i64::MAX;
    assert_eq!(
        rows(&url).await.unwrap(),
        [
            row(1_759_000_000, 9_260_479, 1, 1, 11, 12),
            row(1_759_000_024, 9_260_481, 1, 1, 41, max),
            row(1_759_000_000, 9_260_479, 1, 2, 21, 0),
            row(1_759_000_000, 9_260_479, 65_535, 3, max, 31),
        ]
    );
}

#[tokio::test]
async fn writing_a_batch_twice_leaves_the_same_rows() {
    let (store, url) = support::migrated().await;
    let mut tx = store.begin().await.unwrap();
    insert_epoch_dividends(&mut tx, &batch()).await.unwrap();
    tx.commit().await.unwrap();
    let once = rows(&url).await.unwrap();

    let mut tx = store.begin().await.unwrap();
    insert_epoch_dividends(&mut tx, &batch()).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(once.len(), 4);
    assert_eq!(rows(&url).await.unwrap(), once);
}

#[tokio::test]
async fn a_dividend_with_no_stake_at_epoch_is_missing_and_names_its_block() {
    let (store, url) = support::migrated().await;
    let mut bad = batch();
    bad[2].dividends[0].stake_at_epoch = None;
    let mut tx = store.begin().await.unwrap();

    let err = insert_epoch_dividends(&mut tx, &bad).await.unwrap_err();

    assert!(
        matches!(
            err,
            StoreError::Missing { column: "epoch_dividend.stake_at_epoch", block }
                if block == BlockNumber::new(9_260_481)
        ),
        "{err:?}"
    );
    assert_eq!(
        err.to_string(),
        "block 9260481 has no value for column epoch_dividend.stake_at_epoch"
    );
    tx.commit().await.unwrap();
    assert_eq!(rows(&url).await.unwrap(), []);
}

#[tokio::test]
async fn an_amount_beyond_bigint_is_an_overflow_that_names_its_column() {
    let too_big = u64::try_from(i64::MAX).unwrap() + 1;
    type Setter = fn(&mut EpochDividend, u64);
    let cases: [(&str, Setter); 2] = [
        ("epoch_dividend.dividend", |d, v| d.dividend = v),
        ("epoch_dividend.stake_at_epoch", |d, v| {
            d.stake_at_epoch = Some(v);
        }),
    ];
    let (store, url) = support::migrated().await;

    for (column, set) in cases {
        let mut bad = batch();
        set(&mut bad[0].dividends[1], too_big);
        let mut tx = store.begin().await.unwrap();

        let err = insert_epoch_dividends(&mut tx, &bad).await.unwrap_err();

        assert!(
            matches!(err, StoreError::Overflow { column: c, value } if c == column && value == i128::from(too_big)),
            "{column}: {err:?}"
        );
        tx.commit().await.unwrap();
        assert_eq!(rows(&url).await.unwrap(), [], "{column}");
    }
}

#[tokio::test]
async fn the_table_rejects_a_zero_dividend() {
    let (store, url) = support::migrated().await;
    let mut bad = batch();
    bad[0].dividends[0].dividend = 0;
    let mut tx = store.begin().await.unwrap();

    let err = insert_epoch_dividends(&mut tx, &bad).await.unwrap_err();

    let code = match &err {
        StoreError::Db(db) => sqlstate(db),
        _ => None,
    };
    assert_eq!(code.as_deref(), Some("23514"), "{err:?}");
    drop(tx);
    assert_eq!(rows(&url).await.unwrap(), []);
}

#[tokio::test]
async fn the_table_rejects_a_null_stake_at_epoch() {
    let (_, url) = support::migrated().await;

    let err = execute(
        &url,
        "INSERT INTO epoch_dividend (ts, block_number, netuid, hotkey, dividend, stake_at_epoch) \
         VALUES (now(), 9260479, 1, decode(repeat('01', 32), 'hex'), 11, NULL)",
    )
    .await
    .unwrap_err();

    assert_eq!(sqlstate(&err).as_deref(), Some("23502"), "{err:?}");
    assert_eq!(rows(&url).await.unwrap(), []);
}

#[tokio::test]
async fn epoch_times_reads_a_time_range_with_both_of_its_ends() {
    let (store, _) = support::migrated().await;
    let mut tx = store.begin().await.unwrap();
    insert_epoch_dividends(&mut tx, &batch()).await.unwrap();
    tx.commit().await.unwrap();
    let at = |s: i64| Timestamp(secs(s));
    let epoch =
        |netuid: u16, hotkey: u8, s: i64| (NetUid::new(netuid), Hotkey::new([hotkey; 32]), at(s));

    let both_times = store.epoch_times(at(1_759_000_000), at(1_759_000_024));
    let the_later = store.epoch_times(at(1_759_000_001), at(1_759_000_024));
    let between = store.epoch_times(at(1_759_000_001), at(1_759_000_023));

    assert_eq!(
        both_times.await.unwrap(),
        [
            epoch(1, 1, 1_759_000_000),
            epoch(1, 2, 1_759_000_000),
            epoch(65_535, 3, 1_759_000_000),
            epoch(1, 1, 1_759_000_024),
        ]
    );
    assert_eq!(the_later.await.unwrap(), [epoch(1, 1, 1_759_000_024)]);
    assert_eq!(between.await.unwrap(), []);
}
