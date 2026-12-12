//! `GET /pools`.

use crate::support::{Events, one_connection, prepared_plan};
use crate::{db, get};
use axum::http::StatusCode;
use bt_store::Store;
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use serde_json::json;
use sqlx::PgTransaction;

const TIP_BLOCK: i32 = 1_000;

/// The time of the tip block. It is more than 26 hours before any run of this test, so a window
/// that ended at the clock would hold no row.
fn tip() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2025, 11, 12, 16, 0, 0).unwrap()
}

/// One `subnet_price` row: `(netuid, seconds before the tip, block, price, tao_reserve,
/// alpha_reserve, alpha_out, lifetime_volume)`.
type PriceRow = (i32, i64, i32, i64, i64, i64, i64, &'static str);

const HOUR: i64 = 3_600;

/// The rows at the tip block, each with the day-ago row its line names.
///
/// - 1: the newest of the four rows around the 24 to 26 hour window is 24.5 hours old, at block
///   700. Its row one block before the tip is not current.
/// - 2: the day-ago row is 24 hours old, on the window's inclusive end. The price fell to a
///   third, and the volume counter went down.
/// - 3: the only older row is 26 hours old, on the window's exclusive end, so there is none.
/// - 4: no row at the tip block, so it is left out.
/// - 5: every amount at its column's limit, and a day-ago price of 0.
/// - 10: no change, and sorted after 5.
#[rustfmt::skip]
const ROWS: &[PriceRow] = &[
    (10, 0, TIP_BLOCK, 2_000_000_000, 1_000_000_000, 2_000_000_000, 500_000_000, "100"),
    (10, 24 * HOUR + 12, 719, 2_000_000_000, 1, 1, 1, "100"),
    (5, 0, TIP_BLOCK, i64::MAX, i64::MAX, i64::MAX, i64::MAX, U128_MAX),
    (5, 25 * HOUR, 650, 0, 1, 1, 1, "40"),
    (3, 0, TIP_BLOCK, 0, 0, 0, 0, "0"),
    (3, 26 * HOUR, 550, 7, 1, 1, 1, "1"),
    (4, 12, TIP_BLOCK - 1, 1, 1, 1, 1, "1"),
    (4, 25 * HOUR, 650, 1, 1, 1, 1, "1"),
    (2, 0, TIP_BLOCK, 1, 7, 123_000_000, 456_789, "5"),
    (2, 24 * HOUR, 720, 3, 1, 1, 1, "10"),
    (1, 0, TIP_BLOCK, 23_400_000, 45_000_000_000_000, 4_000_000_000_000_000, 900_000_000_000_000, "1654321000000000000"),
    (1, 12, TIP_BLOCK - 1, 23_000_000, 1, 1, 1, "1"),
    (1, 23 * HOUR, 800, 1, 1, 1, 1, "1"),
    (1, 24 * HOUR + 30 * 60, 700, 22_100_000, 1, 1, 1, "1000000000000000000"),
    (1, 25 * HOUR + 30 * 60, 600, 999, 1, 1, 1, "1"),
    (1, 27 * HOUR, 500, 7, 1, 1, 1, "1"),
];

const U128_MAX: &str = "340282366920938463463374607431768211455";

/// The body for `ROWS`. Subnet 3 has no day-ago row, so each value that needs one is `null`.
/// Subnet 5 has one whose price is 0, and the counter of subnet 2 went down.
const BODY: &str = concat!(
    r#"[{"netuid":1,"total_tao":"45000000000000","total_alpha":"4900000000000000","price":"0.0234","price_change_1d":0.058823529411764705,"market_cap":"114660000000000","volume_1d_rao":"654321000000000000","day_ago_block":700},"#,
    r#"{"netuid":2,"total_tao":"7","total_alpha":"123456789","price":"0.000000001","price_change_1d":-0.6666666666666666,"market_cap":"0.123456789","volume_1d_rao":null,"day_ago_block":720},"#,
    r#"{"netuid":3,"total_tao":"0","total_alpha":"0","price":"0","price_change_1d":null,"market_cap":"0","volume_1d_rao":null,"day_ago_block":null},"#,
    r#"{"netuid":5,"total_tao":"9223372036854775807","total_alpha":"18446744073709551614","price":"9223372036.854775807","price_change_1d":null,"market_cap":"170141183460469231694793815568.465002498","volume_1d_rao":"340282366920938463463374607431768211415","day_ago_block":650},"#,
    r#"{"netuid":10,"total_tao":"1000000000","total_alpha":"2500000000","price":"2","price_change_1d":0.0,"market_cap":"5000000000","volume_1d_rao":"0","day_ago_block":719}]"#,
);

/// `rows`, and each of `subnets` as `(netuid, registered_block)`.
async fn seeded(rows: &[PriceRow], subnets: &[(i32, i32)]) -> Store {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    for &row in rows {
        price(&mut tx, row).await;
    }
    for &(netuid, registered_block) in subnets {
        subnet(&mut tx, netuid, registered_block).await;
    }
    tx.commit().await.unwrap();

    store
}

async fn subnet(tx: &mut PgTransaction<'_>, netuid: i32, registered_block: i32) {
    sqlx::query(
        "INSERT INTO subnet (netuid, registered_block, seen_block, seen_ts) \
         VALUES ($1, $2, $2, to_timestamp(0))",
    )
    .bind(netuid)
    .bind(registered_block)
    .execute(&mut **tx)
    .await
    .unwrap();
}

async fn price(
    tx: &mut PgTransaction<'_>,
    (netuid, secs_before_tip, block, price, tao_reserve, alpha_reserve, alpha_out, volume): PriceRow,
) {
    sqlx::query(
        "INSERT INTO subnet_price \
             (ts, block_number, netuid, price, tao_reserve, alpha_reserve, alpha_out, lifetime_volume) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8::numeric)",
    )
    .bind(tip() - TimeDelta::seconds(secs_before_tip))
    .bind(block)
    .bind(netuid)
    .bind(price)
    .bind(tao_reserve)
    .bind(alpha_reserve)
    .bind(alpha_out)
    .bind(volume)
    .execute(&mut **tx)
    .await
    .unwrap();
}

#[tokio::test]
async fn pools_compares_each_subnet_at_the_tip_with_its_row_a_day_before() {
    let from_block_0 = [1, 2, 3, 4, 5, 10].map(|netuid| (netuid, 0));
    let store = seeded(ROWS, &from_block_0).await;
    let (events, _guard) = Events::record();

    let answer = get(store.clone(), "/pools").await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.header("content-type"), Some("application/json"));
    assert_eq!(answer.header("cache-control"), Some("public, max-age=12"));
    assert_eq!(answer.body, BODY);
    assert_eq!(
        events.with("lifetime volume"),
        [
            "WARN message=a subnet's lifetime volume went down, so its volume over the day is \
          null netuid=2 lifetime_volume=5 day_ago_lifetime_volume=10 "
        ]
    );
    let pools = store.pools_at_tip().await.unwrap().unwrap();
    assert_eq!(pools.tip_block.get(), 1_000);
    assert_eq!(pools.tip_ts.0, tip());
}

/// Three netuids with the same two rows: one at the tip block, and one 25 hours before it at
/// block 400, at half the price and 60 rao less volume.
///
/// - 6: registered at block 400, so the older row is its own.
/// - 7: registered at block 401, so the older row is of the subnet that held the netuid before.
/// - 8: no stored registration.
#[tokio::test]
async fn pools_compares_a_subnet_only_with_rows_from_its_registration_block_on() {
    let rows: Vec<PriceRow> = [6, 7, 8]
        .into_iter()
        .flat_map(|netuid| {
            [
                (netuid, 0, TIP_BLOCK, 2_000_000_000, 1, 1, 1, "100"),
                (netuid, 25 * HOUR, 400, 1_000_000_000, 1, 1, 1, "40"),
            ]
        })
        .collect();
    let store = seeded(&rows, &[(6, 400), (7, 401)]).await;

    let answer = get(store, "/pools").await;

    let pools: Vec<serde_json::Value> = serde_json::from_str(&answer.body).unwrap();
    let changes: Vec<serde_json::Value> = pools
        .iter()
        .map(|pool| {
            json!([
                pool["netuid"],
                pool["price_change_1d"],
                pool["volume_1d_rao"],
                pool["day_ago_block"]
            ])
        })
        .collect();
    assert_eq!(
        changes,
        [
            json!([6, 1.0, "60", 400]),
            json!([7, null, null, null]),
            json!([8, null, null, null])
        ]
    );
}

#[tokio::test]
async fn pools_answers_an_empty_array_for_an_empty_table() {
    let (store, _) = db::migrated().await;

    let answer = get(store, "/pools").await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.body, "[]");
    assert_eq!(answer.header("cache-control"), Some("public, max-age=12"));
}

/// Reads the plan of the statement the store prepared, with 128 subnets and a row every 12
/// seconds at the tip and from 23 h 50 min to 26 h 10 min before it, 89,856 rows.
#[tokio::test]
async fn pools_reads_each_day_ago_row_through_the_primary_key() {
    let (_, url) = db::migrated().await;
    let store = Store::connect(&url, one_connection()).await.unwrap();
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO subnet_price \
             (ts, block_number, netuid, price, tao_reserve, alpha_reserve, alpha_out, lifetime_volume) \
         SELECT $1 - b * INTERVAL '12 seconds', 100000 - b, n, 1000 + b, 1, 1, 1, 9000 - b \
         FROM (SELECT 0 UNION ALL SELECT generate_series(7150, 7850)) blocks(b), \
             generate_series(1, 128) n \
         ORDER BY b DESC",
    )
    .bind(tip())
    .execute(&mut *tx)
    .await
    .unwrap();
    for netuid in 1..=128 {
        subnet(&mut tx, netuid, 0).await;
    }
    tx.commit().await.unwrap();
    let mut tx = store.begin().await.unwrap();
    sqlx::query("ANALYZE subnet_price")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let pools = store.pools_at_tip().await.unwrap().unwrap();
    assert_eq!(pools.rows.len(), 128);
    let (_, day_ago) = pools.rows.first().unwrap();
    assert_eq!(day_ago.unwrap().price, 1000 + 7200);

    let plan = prepared_plan(&store, "%LEFT JOIN LATERAL%", "").await;

    let lateral_start = plan
        .lines()
        .position(|line| line.contains("Limit") && line.contains("loops=128"));
    assert!(lateral_start.is_some(), "{plan}");
    let lateral = plan
        .lines()
        .skip(lateral_start.unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(lateral.contains("subnet_price_pkey"), "{plan}");
    assert!(!lateral.contains("Seq Scan"), "{plan}");
    assert!(!lateral.contains("Sort"), "{plan}");
}

/// A compressed chunk has no index on `ts`. A plain join from the tip to the rows at the tip
/// block then has no way to probe it, and reads every row of every chunk.
#[tokio::test]
async fn pools_reads_no_chunk_the_policy_compressed() {
    let (_, url) = db::migrated().await;
    let store = Store::connect(&url, one_connection()).await.unwrap();
    let mut tx = store.begin().await.unwrap();
    for row in [
        (1, 0, TIP_BLOCK, 5, 1, 1, 1, "9"),
        (2, 0, TIP_BLOCK, 6, 1, 1, 1, "9"),
        (1, 25 * HOUR, 0, 4, 1, 1, 1, "2"),
        (1, 72 * HOUR, 0, 3, 1, 1, 1, "1"),
        (2, 72 * HOUR, 0, 3, 1, 1, 1, "1"),
    ] {
        price(&mut tx, row).await;
    }
    for netuid in [1, 2] {
        subnet(&mut tx, netuid, 0).await;
    }
    let compressed: Vec<String> = sqlx::query_scalar(
        "SELECT compress_chunk(chunk)::text FROM show_chunks('subnet_price', older_than => $1) chunk",
    )
    .bind(tip() - TimeDelta::hours(48))
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(compressed.len(), 1, "{compressed:?}");
    sqlx::query("ANALYZE subnet_price")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let pools = store.pools_at_tip().await.unwrap().unwrap();
    let prices: Vec<(u64, Option<u64>)> = pools
        .rows
        .iter()
        .map(|(cur, day_ago)| (cur.price, day_ago.map(|row| row.price)))
        .collect();
    assert_eq!(prices, [(5, Some(4)), (6, None)]);

    let plan = prepared_plan(&store, "%LEFT JOIN LATERAL%", "").await;
    let compressed_scans: Vec<&str> = plan
        .lines()
        .filter(|line| line.contains("ColumnarScan"))
        .collect();
    assert!(!compressed_scans.is_empty(), "{plan}");
    for scan in compressed_scans {
        assert!(scan.contains("never executed"), "{plan}");
    }
}
