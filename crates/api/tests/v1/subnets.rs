//! `GET /v1/subnets`.

use crate::support::{Events, no_database, one_connection, prepared_plan};
use crate::{db, get};
use axum::http::StatusCode;
use bt_domain::Rao;
use bt_store::{Page, Store};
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
/// - 5: every amount at its column's limit, and a day-ago price of 0, so no price change.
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

/// The rows of the body.
fn listed(body: &str) -> Vec<serde_json::Value> {
    crate::support::data(body)
}

/// The identities of subnets 1 and 10, and of 64, which has no pool. Subnet 10 has every field
/// but `additional`, and subnet 1 a name alone.
const IDENTITIES: &str = "(10, 'Chutes', 'Serverless compute', 'https://chutes.ai', \
     'https://github.com/chutesai/chutes', 'https://discord.gg/chutes', 'support@chutes.ai', \
     'https://example.com/logo.png', NULL, 9000), \
     (1, 'Apex', NULL, NULL, NULL, NULL, NULL, NULL, NULL, 8900), \
     (64, 'No pool', NULL, NULL, NULL, NULL, NULL, NULL, NULL, 8800)";

async fn identities(store: &Store) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query(&format!(
        "INSERT INTO subnet_identity \
             (netuid, name, description, url, github_repo, discord, contact, logo_url, additional, \
              updated_block) \
         VALUES {IDENTITIES}"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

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
async fn subnets_compares_each_subnet_at_the_tip_with_its_row_a_day_before() {
    let from_block_0 = [1, 2, 3, 4, 5, 10].map(|netuid| (netuid, 0));
    let store = seeded(ROWS, &from_block_0).await;
    identities(&store).await;
    let (events, _guard) = Events::record();

    let answer = get(store.clone(), "/v1/subnets").await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.header("content-type"), Some("application/json"));
    assert_eq!(answer.header("cache-control"), Some("public, max-age=12"));
    insta::assert_snapshot!(answer.body);
    assert_eq!(
        events.with("lifetime volume"),
        [
            "WARN message=a subnet's lifetime volume went down, so its volume over the day is \
          null netuid=2 lifetime_volume=5 day_ago_lifetime_volume=10 "
        ]
    );
    let subnets = store
        .subnets_at_tip(Page::first(1_000))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(subnets.tip_block.get(), 1_000);
    assert_eq!(subnets.tip_ts.0, tip());
}

/// Subnet 1 is at 0.0234 TAO per alpha, with 4,900,000 alpha in all. The market cap of subnet 2
/// is 0.123456789 rao, which is 0 whole rao.
#[tokio::test]
async fn subnets_serve_each_amount_as_an_integer_string_under_a_name_that_ends_in_its_unit() {
    let store = seeded(ROWS, &[]).await;

    let answer = get(store, "/v1/subnets").await;

    let subnets = listed(&answer.body);
    let amounts = |subnet: &serde_json::Value| -> Vec<(String, serde_json::Value)> {
        let fields = subnet.as_object().unwrap().iter();
        fields
            .filter(|(name, _)| name.ends_with("_rao") || name.ends_with("_alpha_raw"))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    };
    let amount = |name: &str, digits: &str| (name.to_owned(), json!(digits));
    assert_eq!(
        amounts(subnets.first().unwrap()),
        [
            amount("alpha_out_alpha_raw", "900000000000000"),
            amount("alpha_reserve_alpha_raw", "4000000000000000"),
            amount("market_cap_rao", "114660000000000"),
            amount("price_rao", "23400000"),
            amount("tao_reserve_rao", "45000000000000"),
            ("volume_1d_rao".to_owned(), serde_json::Value::Null),
        ]
    );
    assert_eq!(
        amounts(subnets.get(1).unwrap()),
        [
            amount("alpha_out_alpha_raw", "456789"),
            amount("alpha_reserve_alpha_raw", "123000000"),
            amount("market_cap_rao", "0"),
            amount("price_rao", "1"),
            amount("tao_reserve_rao", "7"),
            ("volume_1d_rao".to_owned(), serde_json::Value::Null),
        ]
    );
    let names: Vec<&String> = subnets
        .first()
        .unwrap()
        .as_object()
        .unwrap()
        .keys()
        .collect();
    assert_eq!(
        names,
        [
            "alpha_out_alpha_raw",
            "alpha_reserve_alpha_raw",
            "day_ago_block",
            "identity",
            "market_cap_rao",
            "netuid",
            "price_change_1d",
            "price_rao",
            "tao_reserve_rao",
            "volume_1d_rao"
        ]
    );
}

#[tokio::test]
async fn subnets_pages_follow_the_cursor_in_the_order_of_the_netuid() {
    let store = seeded(ROWS, &[]).await;
    let app = bt_api::router(crate::support::state(store, bt_api::ApiConfig::default()));

    let pages = crate::support::pages(app, "/v1/subnets?limit=2").await;

    let netuids: Vec<Vec<serde_json::Value>> = pages
        .iter()
        .map(|page| {
            let netuids = page
                .iter()
                .map(|subnet| subnet.get("netuid").unwrap().clone());
            netuids.collect()
        })
        .collect();
    assert_eq!(
        netuids,
        [
            vec![json!(1), json!(2)],
            vec![json!(3), json!(5)],
            vec![json!(10)]
        ]
    );
}

/// Netuid 4 has rows and none at the tip block, and root never has a pool.
#[tokio::test]
async fn subnet_answers_one_row_of_the_list_and_404_for_a_netuid_with_no_pool() {
    let store = seeded(ROWS, &[]).await;
    identities(&store).await;
    let list = get(store.clone(), "/v1/subnets").await;

    let one = get(store.clone(), "/v1/subnets/10").await;

    assert_eq!(one.status, StatusCode::OK);
    let body: serde_json::Value = serde_json::from_str(&one.body).unwrap();
    let keys: Vec<&String> = body.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["as_of", "data"]);
    assert_eq!(body.get("data"), listed(&list.body).last());
    assert_eq!(body.pointer("/data/identity/name"), Some(&json!("Chutes")));
    for netuid in [0, 4, 6, 65_535] {
        let answer = get(store.clone(), &format!("/v1/subnets/{netuid}")).await;

        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{netuid}");
        assert_eq!(
            answer.body,
            r#"{"detail":"subnet not found","status":404,"title":"Not Found","type":"/problems/not-found"}"#,
            "{netuid}"
        );
        assert_eq!(answer.header("etag"), None, "{netuid}");
    }
    let malformed = get(store, "/v1/subnets/70000").await;
    assert_eq!(malformed.status, StatusCode::BAD_REQUEST);
}

/// A subnet is listed when it has a pool at the tip block. Its identity is an object when its
/// owner set one, and `null` otherwise. An identity with no pool is not listed.
#[tokio::test]
async fn subnets_carry_the_identity_the_owner_set_and_null_without_one() {
    let from_block_0 = [1, 2, 3, 4, 5, 10].map(|netuid| (netuid, 0));
    let store = seeded(ROWS, &from_block_0).await;
    identities(&store).await;

    let answer = get(store, "/v1/subnets").await;

    let identities: Vec<serde_json::Value> = listed(&answer.body)
        .iter()
        .map(|subnet| json!([subnet["netuid"], subnet["identity"]]))
        .collect();
    assert_eq!(
        identities,
        [
            json!([1, {"name": "Apex", "description": null, "url": null, "github_repo": null,
                "discord": null, "contact": null, "logo_url": null, "additional": null,
                "updated_at_block": 8900}]),
            json!([2, null]),
            json!([3, null]),
            json!([5, null]),
            json!([10, {"name": "Chutes", "description": "Serverless compute",
                "url": "https://chutes.ai", "github_repo": "https://github.com/chutesai/chutes",
                "discord": "https://discord.gg/chutes", "contact": "support@chutes.ai",
                "logo_url": "https://example.com/logo.png", "additional": null,
                "updated_at_block": 9000}]),
        ]
    );
}

#[tokio::test]
async fn subnets_answers_503_without_cache_control_while_the_database_is_down() {
    let answer = get(no_database(), "/v1/subnets").await;

    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        answer.body,
        r#"{"detail":"database unavailable","status":503,"title":"Service Unavailable","type":"/problems/unavailable"}"#
    );
    assert_eq!(answer.header("retry-after"), Some("1"));
    assert_eq!(answer.header("cache-control"), None);
}

/// Three netuids with the same two rows: one at the tip block, and one 25 hours before it at
/// block 400, at half the price and 60 rao less volume.
///
/// - 6: registered at block 400, so the older row is its own.
/// - 7: registered at block 401, so the older row is of the subnet that held the netuid before.
/// - 8: no stored registration.
#[tokio::test]
async fn subnets_compares_a_subnet_only_with_rows_from_its_registration_block_on() {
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

    let answer = get(store, "/v1/subnets").await;

    let changes: Vec<serde_json::Value> = listed(&answer.body)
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
async fn subnets_answers_an_empty_list_for_an_empty_table() {
    let (store, _) = db::migrated().await;

    let answer = get(store, "/v1/subnets").await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(
        answer.body,
        concat!(
            r#"{"data":[],"as_of":{"block":null,"time":null,"#,
            r#""sources":{"epochs":null,"identities":null,"prices":null}},"next_cursor":null}"#
        )
    );
    assert_eq!(answer.header("cache-control"), Some("public, max-age=12"));
}

/// Reads the plan of the statement the store prepared, with 128 subnets and a row every 12
/// seconds at the tip and from 23 h 50 min to 26 h 10 min before it, 89,856 rows.
#[tokio::test]
async fn subnets_reads_each_day_ago_row_through_the_primary_key() {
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

    let subnets = store
        .subnets_at_tip(Page::first(1_000))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(subnets.rows.len(), 128);
    let day_ago = subnets.rows.first().unwrap().day_ago;
    assert_eq!(day_ago.unwrap().price, Rao::new(1000 + 7200));

    let plan = prepared_plan(&store, "%LEFT JOIN LATERAL%", "(-1, 1000)").await;

    let lateral_start = plan
        .lines()
        .position(|line| line.contains("Limit") && line.contains("loops=128"));
    assert!(lateral_start.is_some(), "{plan}");
    let indent = |line: &str| line.len() - line.trim_start().len();
    let limit = plan.lines().nth(lateral_start.unwrap()).unwrap();
    // The lines under the `Limit` node, which are the read of one day-ago row.
    let lateral = plan
        .lines()
        .skip(lateral_start.unwrap() + 1)
        .take_while(|line| indent(line) > indent(limit))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(lateral.contains("subnet_price_pkey"), "{plan}");
    assert!(!lateral.contains("Seq Scan"), "{plan}");
    assert!(!lateral.contains("Sort"), "{plan}");
}

/// PostgreSQL plans a prepared statement for its values on the first five runs, and may keep one
/// plan for every value from the sixth. With the tip rows asked for as a range of time from a
/// minute before the tip, that plan walked the whole primary key in the order of the netuid.
#[tokio::test]
async fn subnets_reads_the_tip_rows_by_their_time_on_each_of_seven_runs() {
    let (_, url) = db::migrated().await;
    let store = Store::connect(&url, one_connection()).await.unwrap();
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO subnet_price \
             (ts, block_number, netuid, price, tao_reserve, alpha_reserve, alpha_out, lifetime_volume) \
         SELECT $1 - b * INTERVAL '12 seconds', 100000 - b, n, 1000 + b, 1, 1, 1, 9000 - b \
         FROM generate_series(0, 300) b, generate_series(1, 16) n \
         ORDER BY b DESC",
    )
    .bind(tip())
    .execute(&mut *tx)
    .await
    .unwrap();
    for netuid in 1..=16 {
        subnet(&mut tx, netuid, 0).await;
    }
    tx.commit().await.unwrap();
    let mut tx = store.begin().await.unwrap();
    sqlx::query("ANALYZE subnet_price")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let subnets = store
        .subnets_at_tip(Page::first(1_000))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(subnets.rows.len(), 16);

    for run in 1..=7 {
        let plan = prepared_plan(&store, "%LEFT JOIN LATERAL%", "(-1, 1000)").await;

        let by_time: Vec<&str> = plan
            .lines()
            .filter(|line| line.contains("Index Cond: (ts = "))
            .collect();
        assert!(!by_time.is_empty(), "run {run}:\n{plan}");
        // A probe of the primary key names one netuid. A walk of it has a bound on the netuid.
        assert!(
            !plan.contains("Index Cond: ((netuid > "),
            "run {run}:\n{plan}"
        );
    }
}

/// A compressed chunk has no index on `ts`. A plain join from the tip to the rows at the tip
/// block then has no way to probe it, and reads every row of every chunk.
#[tokio::test]
async fn subnets_reads_no_chunk_the_policy_compressed() {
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

    let subnets = store
        .subnets_at_tip(Page::first(1_000))
        .await
        .unwrap()
        .unwrap();
    let prices: Vec<(u64, Option<u64>)> = subnets
        .rows
        .iter()
        .map(|row| {
            (
                row.pool.price.get(),
                row.day_ago.map(|day_ago| day_ago.price.get()),
            )
        })
        .collect();
    assert_eq!(prices, [(5, Some(4)), (6, None)]);

    let plan = prepared_plan(&store, "%LEFT JOIN LATERAL%", "(-1, 1000)").await;
    let compressed_scans: Vec<&str> = plan
        .lines()
        .filter(|line| line.contains("ColumnarScan"))
        .collect();
    assert!(!compressed_scans.is_empty(), "{plan}");
    for scan in compressed_scans {
        assert!(scan.contains("never executed"), "{plan}");
    }
}
