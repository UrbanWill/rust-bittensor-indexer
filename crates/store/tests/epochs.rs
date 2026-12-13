#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
//! The `epoch_dividend` batch insert against a real database.

use bt_test_support::db as support;

use bt_domain::{
    Alpha, BlockHash, BlockNumber, BlockRef, BlockState, Declared, EpochDividend, Epochs, Hotkey,
    NetUid, SpecAt, SpecVersion, Timestamp,
};
use bt_store::{StoreError, insert_epoch_dividends, insert_subnet_epochs};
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
        ran_epoch: Declared::Present(paid_netuids(&dividends)),
        dividends,
        registrations: Declared::Present(vec![]),
    }
}

fn paid_netuids(dividends: &[EpochDividend]) -> Vec<NetUid> {
    let mut netuids: Vec<NetUid> = dividends.iter().map(|d| d.netuid).collect();
    netuids.dedup();
    netuids
}

fn dividend(netuid: u16, hotkey: u8, dividend: u64, stake_at_epoch: u64) -> EpochDividend {
    EpochDividend {
        netuid: NetUid::new(netuid),
        hotkey: Hotkey::new([hotkey; 32]),
        dividend: Alpha::new(dividend),
        stake_at_epoch: Some(Alpha::new(stake_at_epoch)),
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

/// A backfill writes the dividends of a compressed chunk again, and one that the chunk lacks.
/// The chunk keeps one row of each, and stays compressed.
#[tokio::test]
async fn a_batch_written_again_into_a_compressed_chunk_adds_only_the_rows_it_lacked() {
    let (store, url) = support::migrated().await;
    let mut tx = store.begin().await.unwrap();
    insert_epoch_dividends(&mut tx, &batch()).await.unwrap();
    tx.commit().await.unwrap();
    let once = rows(&url).await.unwrap();
    execute(
        &url,
        "SELECT compress_chunk(c) FROM show_chunks('epoch_dividend') c",
    )
    .await
    .unwrap();
    let mut again = batch();
    again[1] = block(9_260_480, secs(1_759_000_012), vec![dividend(2, 4, 5, 6)]);

    let mut tx = store.begin().await.unwrap();
    insert_epoch_dividends(&mut tx, &again).await.unwrap();
    tx.commit().await.unwrap();

    let mut expected = once;
    expected.insert(3, row(1_759_000_012, 9_260_480, 2, 4, 5, 6));
    assert_eq!(rows(&url).await.unwrap(), expected);
    let mut conn = PgConnection::connect(&url).await.unwrap();
    let compressed: Vec<bool> = sqlx::query_scalar(
        "SELECT is_compressed FROM timescaledb_information.chunks \
         WHERE hypertable_name = 'epoch_dividend'",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();
    assert_eq!(compressed, [true]);
}

async fn epochs(url: &str) -> Vec<(DateTime<Utc>, i32, i32)> {
    let mut conn = PgConnection::connect(url).await.unwrap();
    sqlx::query_as("SELECT ts, block_number, netuid FROM subnet_epoch ORDER BY netuid, ts")
        .fetch_all(&mut conn)
        .await
        .unwrap()
}

/// Subnet 5 ran an epoch at the first block and paid no hotkey.
fn batch_with_an_unpaid_epoch() -> Vec<Epochs> {
    let mut batch = batch();
    batch[0].ran_epoch =
        Declared::Present(vec![NetUid::new(1), NetUid::new(5), NetUid::new(65_535)]);
    batch
}

#[tokio::test]
async fn every_epoch_of_a_batch_is_a_row_also_one_that_paid_no_hotkey() {
    let (store, url) = support::migrated().await;
    let mut tx = store.begin().await.unwrap();

    insert_subnet_epochs(&mut tx, &batch_with_an_unpaid_epoch())
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(
        epochs(&url).await,
        [
            (secs(1_759_000_000), 9_260_479, 1),
            (secs(1_759_000_024), 9_260_481, 1),
            (secs(1_759_000_000), 9_260_479, 5),
            (secs(1_759_000_000), 9_260_479, 65_535),
        ]
    );
}

#[tokio::test]
async fn writing_the_epochs_of_a_batch_twice_leaves_the_same_rows() {
    let (store, url) = support::migrated().await;
    for _ in 0..2 {
        let mut tx = store.begin().await.unwrap();
        insert_subnet_epochs(&mut tx, &batch_with_an_unpaid_epoch())
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    assert_eq!(epochs(&url).await.len(), 4);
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
        ("epoch_dividend.dividend", |d, v| d.dividend = Alpha::new(v)),
        ("epoch_dividend.stake_at_epoch", |d, v| {
            d.stake_at_epoch = Some(Alpha::new(v));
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
    bad[0].dividends[0].dividend = Alpha::ZERO;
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
