//! The `subnet_price` batch insert against a real database.

use bt_test_support::db as support;

use bigdecimal::BigDecimal;
use bt_domain::{
    Alpha, BlockHash, BlockNumber, BlockRef, BlockState, NetUid, PricePoint, PriceSource, Prices,
    Rao, RaoSum, SpecAt, SpecVersion, Timestamp,
};
use bt_store::{StoreError, insert_prices};
use chrono::{DateTime, TimeZone, Utc};
use sqlx::{Connection, PgConnection};

type Row = (DateTime<Utc>, i32, i32, i64, i64, i64, i64, BigDecimal);
type Setter = fn(&mut PricePoint, u64);

fn secs(secs: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(secs, 0).unwrap()
}

fn block(number: u32, ts: DateTime<Utc>, points: Vec<PricePoint>) -> Prices {
    Prices {
        state: BlockState {
            at: BlockRef {
                number: BlockNumber::new(number),
                hash: BlockHash([7; 32]),
                spec: SpecAt {
                    executed_by: SpecVersion::new(300),
                    state: SpecVersion::new(300),
                },
            },
            ts: Timestamp(ts),
        },
        source: PriceSource::AllSubnetsApi,
        points,
    }
}

fn point(netuid: u16, n: u64, lifetime_volume: u128) -> PricePoint {
    PricePoint {
        netuid: NetUid::new(netuid),
        price: Rao::new(n * 10 + 1),
        tao_reserve: Rao::new(n * 10 + 2),
        alpha_reserve: Alpha::new(n * 10 + 3),
        alpha_out: Alpha::new(n * 10 + 4),
        lifetime_volume: RaoSum::new(lifetime_volume),
    }
}

fn batch() -> Vec<Prices> {
    vec![
        block(
            4_920_350,
            secs(1_739_482_836),
            vec![point(1, 1, 5), point(2, 2, 25), point(65_535, 3, u128::MAX)],
        ),
        block(
            4_920_351,
            secs(1_739_482_848),
            vec![point(1, 4, 45), point(2, 5, u128::from(u64::MAX) + 1)],
        ),
    ]
}

fn row(ts: i64, block: i32, netuid: i32, n: i64, lifetime_volume: impl Into<BigDecimal>) -> Row {
    (
        secs(ts),
        block,
        netuid,
        n * 10 + 1,
        n * 10 + 2,
        n * 10 + 3,
        n * 10 + 4,
        lifetime_volume.into(),
    )
}

async fn rows(url: &str) -> Result<Vec<Row>, sqlx::Error> {
    let mut conn = PgConnection::connect(url).await?;
    sqlx::query_as(
        "SELECT ts, block_number, netuid, price, tao_reserve, alpha_reserve, alpha_out, lifetime_volume \
         FROM subnet_price ORDER BY netuid, ts",
    )
    .fetch_all(&mut conn)
    .await
}

#[tokio::test]
async fn a_batch_reads_back_column_for_column() {
    let (store, url) = support::migrated().await;
    let mut tx = store.begin().await.unwrap();

    insert_prices(&mut tx, &batch()).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(
        rows(&url).await.unwrap(),
        [
            row(1_739_482_836, 4_920_350, 1, 1, 5),
            row(1_739_482_848, 4_920_351, 1, 4, 45),
            row(1_739_482_836, 4_920_350, 2, 2, 25),
            row(
                1_739_482_848,
                4_920_351,
                2,
                5,
                BigDecimal::from(u128::from(u64::MAX) + 1)
            ),
            row(
                1_739_482_836,
                4_920_350,
                65_535,
                3,
                BigDecimal::from(u128::MAX)
            ),
        ]
    );
}

#[tokio::test]
async fn writing_a_batch_twice_leaves_the_same_rows() {
    let (store, url) = support::migrated().await;
    let mut tx = store.begin().await.unwrap();
    insert_prices(&mut tx, &batch()).await.unwrap();
    tx.commit().await.unwrap();
    let once = rows(&url).await.unwrap();

    let mut tx = store.begin().await.unwrap();
    insert_prices(&mut tx, &batch()).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(once.len(), 5);
    assert_eq!(rows(&url).await.unwrap(), once);
}

#[tokio::test]
async fn a_transaction_dropped_without_commit_writes_nothing() {
    let (store, url) = support::migrated().await;
    let mut tx = store.begin().await.unwrap();
    insert_prices(&mut tx, &batch()).await.unwrap();

    drop(tx);

    assert_eq!(rows(&url).await.unwrap(), []);
}

#[tokio::test]
async fn an_amount_beyond_bigint_is_an_overflow_that_names_its_column() {
    let too_big = u64::try_from(i64::MAX).unwrap() + 1;
    let cases: [(&str, Setter); 4] = [
        ("subnet_price.price", |p, v| p.price = Rao::new(v)),
        ("subnet_price.tao_reserve", |p, v| {
            p.tao_reserve = Rao::new(v);
        }),
        ("subnet_price.alpha_reserve", |p, v| {
            p.alpha_reserve = Alpha::new(v)
        }),
        ("subnet_price.alpha_out", |p, v| p.alpha_out = Alpha::new(v)),
    ];
    let (store, url) = support::migrated().await;

    for (column, set) in cases {
        let mut bad = batch();
        set(&mut bad[1].points[0], too_big);
        let mut tx = store.begin().await.unwrap();

        let err = insert_prices(&mut tx, &bad).await.unwrap_err();

        assert!(
            matches!(err, StoreError::Overflow { column: c, value } if c == column && value == i128::from(too_big)),
            "{column}: {err:?}"
        );
        tx.commit().await.unwrap();
        assert_eq!(rows(&url).await.unwrap(), [], "{column}");
    }
}
