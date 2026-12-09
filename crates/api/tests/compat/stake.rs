//! `GET /subnets/{netuid}/validators`, on the rows that `validators.test.ts` seeds in the squid.

use crate::{assert_tda_schema, db, get};
use axum::http::StatusCode;
use bt_domain::Hotkey;
use bt_store::Store;
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use serde::Deserialize;
use serde_json::Value;
use sqlx::PgTransaction;

const EARNER: Hotkey = Hotkey::new([1; 32]);
const IDLE: Hotkey = Hotkey::new([2; 32]);
const FULL_TAKE: Hotkey = Hotkey::new([3; 32]);
const SPARSE: Hotkey = Hotkey::new([4; 32]);
const YOUNG_SUBNET_EARNER: Hotkey = Hotkey::new([5; 32]);
const ROOT_FALLING_PRICE: Hotkey = Hotkey::new([6; 32]);
const ROOT_DUST_REDEMPTION: Hotkey = Hotkey::new([7; 32]);
const ROOT_EMPTIED_MID_WINDOW: Hotkey = Hotkey::new([8; 32]);
const ROOT_ZERO_NAV_MID_WINDOW: Hotkey = Hotkey::new([9; 32]);

/// The `//Alice` development account and its address, which no code of ours produced.
const ALICE: Hotkey = Hotkey::new([
    0xd4, 0x35, 0x93, 0xc7, 0x15, 0xfd, 0xd3, 0x1c, 0x61, 0x14, 0x1a, 0xbd, 0x04, 0xa9, 0x9f, 0xd6,
    0x82, 0x2c, 0x85, 0x58, 0x85, 0x4c, 0xcd, 0xe3, 0x9a, 0x56, 0x84, 0xe7, 0xa5, 0x6d, 0xa2, 0x7d,
]);
const ALICE_SS58: &str = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY";

const ROOT: i32 = 0;
const MEASURED_NETUID: i32 = 7;
const YOUNG_NETUID: i32 = 8;
const FULL_TAKE_RAW: i32 = 65_535;

const SHARES: i64 = 1_000_000_000_000;
const BASKET_RATE_ONE: f64 = 4_294_967_296.0;
const BASKET_RATE_STEP: i128 = (1 << 22) + 1;

/// `1.001^8766 − 1`. The earner has 12 hourly epochs of 0.1% on a subnet 12 hours old, so the
/// year holds 730.5 of its windows. The squid asserts only that the value is above 0, because
/// its window ends at its clock.
const EARNER_APY: f64 = 6_383.445_495_408_301;

/// The squid's `NOW()`, and here the `last_block_ts` of both checkpoints. It is on the hour, as
/// the squid's rows are. It is also more than 30 days before any run of this test, so a window
/// that ended at the clock would hold no row.
fn head() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2025, 11, 12, 16, 0, 0).unwrap()
}

fn hours(from: i64, to: i64) -> Vec<i64> {
    (from..=to).collect()
}

/// `validators.test.ts:53-63`: each hotkey's epochs on a subnet, as hours before the head.
fn dividends() -> Vec<(Hotkey, i32, Vec<i64>)> {
    vec![
        (EARNER, MEASURED_NETUID, hours(1, 12)),
        (SPARSE, MEASURED_NETUID, hours(1, 3)),
        (YOUNG_SUBNET_EARNER, YOUNG_NETUID, hours(1, 5)),
        (
            YOUNG_SUBNET_EARNER,
            YOUNG_NETUID,
            hours(40 * 24, 40 * 24 + 9),
        ),
    ]
}

fn falling_share_prices() -> [f64; 11] {
    std::array::from_fn(|i| 1.0 - 0.05 * i as f64)
}

/// `validators.test.ts:33-47`: each fund's share price per daily snapshot, and the snapshot at
/// which it holds no shares.
fn baskets() -> Vec<(Hotkey, [f64; 11], Option<usize>)> {
    let falling = falling_share_prices();
    let mut dust_redemption = falling;
    for price in dust_redemption.iter_mut().skip(8) {
        *price *= 50.0;
    }
    let mut zero_nav = falling;
    zero_nav[5] = 0.0;

    vec![
        (ROOT_FALLING_PRICE, falling, None),
        (ROOT_DUST_REDEMPTION, dust_redemption, None),
        (ROOT_EMPTIED_MID_WINDOW, falling, Some(5)),
        (ROOT_ZERO_NAV_MID_WINDOW, zero_nav, None),
    ]
}

/// `validators.test.ts:65-73`: every row has a stake of 1,000.
fn stakes() -> Vec<(Hotkey, i32)> {
    let mut stakes = vec![
        (EARNER, MEASURED_NETUID),
        (IDLE, MEASURED_NETUID),
        (FULL_TAKE, MEASURED_NETUID),
        (SPARSE, MEASURED_NETUID),
        (IDLE, YOUNG_NETUID),
        (YOUNG_SUBNET_EARNER, YOUNG_NETUID),
    ];
    stakes.extend(baskets().into_iter().map(|(hotkey, ..)| (hotkey, ROOT)));
    stakes
}

/// The rows of `validators.test.ts:75-136`. The squid's windows end at `NOW()`. Ours end at the
/// checkpoints, so both checkpoints stand at `head()`.
async fn seeded() -> Store {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();

    checkpoints(&mut tx).await;
    validator(&mut tx, FULL_TAKE, FULL_TAKE_RAW).await;
    for (hotkey, netuid) in stakes() {
        stake(&mut tx, hotkey, netuid, 1_000).await;
    }
    for (hotkey, netuid, hours_ago) in dividends() {
        for h in hours_ago {
            dividend(&mut tx, hotkey, netuid, -h).await;
        }
    }
    for (hotkey, share_prices, empty_at) in baskets() {
        for (i, share_price) in share_prices.into_iter().enumerate() {
            let shares = if empty_at == Some(i) { 0 } else { SHARES };
            snapshot(&mut tx, hotkey, i, share_price, shares).await;
        }
    }
    tx.commit().await.unwrap();

    store
}

/// One epoch of 0.1%, `hours_after_head` hours from the head.
async fn dividend(tx: &mut PgTransaction<'_>, hotkey: Hotkey, netuid: i32, hours_after_head: i64) {
    sqlx::query(
        "INSERT INTO epoch_dividend (ts, block_number, netuid, hotkey, dividend, stake_at_epoch) \
         VALUES ($1, $2, $3, $4, 1, 1000)",
    )
    .bind(head() + TimeDelta::hours(hours_after_head))
    .bind(100_000 + i32::try_from(hours_after_head).unwrap())
    .bind(netuid)
    .bind(hotkey.bytes().as_slice())
    .execute(&mut **tx)
    .await
    .unwrap();
}

/// Daily snapshot `i` of a fund, where snapshot 10 is at the head and its block.
async fn snapshot(
    tx: &mut PgTransaction<'_>,
    hotkey: Hotkey,
    i: usize,
    share_price: f64,
    shares: i64,
) {
    let days_after_head = i32::try_from(i).unwrap() - 10;
    sqlx::query(
        "INSERT INTO basket_snapshot (ts, block_number, hotkey, rate_bits, shares, nav_tao) \
         VALUES ($1, $2, $3, $4::numeric, $5, $6)",
    )
    .bind(head() + TimeDelta::days(days_after_head.into()))
    .bind(100_000 + days_after_head * 500)
    .bind(hotkey.bytes().as_slice())
    .bind(basket_rate_at(i).to_string())
    .bind(shares)
    .bind((share_price * shares as f64).round() as i64)
    .execute(&mut **tx)
    .await
    .unwrap();
}

/// Both jobs have committed block 100,000, whose time is `head()`.
async fn checkpoints(tx: &mut PgTransaction<'_>) {
    for worker in ["epochs", "baskets"] {
        sqlx::query(
            "INSERT INTO checkpoint \
                 (worker, mode, start_block, last_block, last_block_ts, target_block, blocks_per_sec) \
             VALUES ($1, 'live', 1, 100000, $2, 100000, 0)",
        )
        .bind(worker)
        .bind(head())
        .execute(&mut **tx)
        .await
        .unwrap();
    }
}

async fn validator(tx: &mut PgTransaction<'_>, hotkey: Hotkey, take: i32) {
    sqlx::query(
        "INSERT INTO validator \
             (hotkey, take, global_weighted_stake, global_nominators, active_subnets, snapshot_block) \
         VALUES ($1, $2, 0, 0, 0, 1)",
    )
    .bind(hotkey.bytes().as_slice())
    .bind(take)
    .execute(&mut **tx)
    .await
    .unwrap();
}

async fn stake(tx: &mut PgTransaction<'_>, hotkey: Hotkey, netuid: i32, alpha_stake: i64) {
    sqlx::query(
        "INSERT INTO validator_subnet (hotkey, netuid, alpha_stake, snapshot_block) \
         VALUES ($1, $2, $3, 1)",
    )
    .bind(hotkey.bytes().as_slice())
    .bind(netuid)
    .bind(alpha_stake)
    .execute(&mut **tx)
    .await
    .unwrap();
}

/// `validators.test.ts:30-31`: the rate starts at 2^70 bits and grows by `i × (2^22 + 1)` bits
/// in interval `i`.
fn basket_rate_at(i: usize) -> i128 {
    let i = i128::try_from(i).unwrap();
    (1 << 70) + BASKET_RATE_STEP * i * (i + 1) / 2
}

/// `validators.test.ts:204-213`: each interval's new shares per rao at that interval's share
/// price, over the 10 days the snapshots span.
fn falling_price_root_apr() -> f64 {
    let window_yield: f64 = falling_share_prices()
        .iter()
        .enumerate()
        .skip(1)
        .map(|(i, price)| price * (i as i128 * BASKET_RATE_STEP) as f64 / BASKET_RATE_ONE)
        .sum();
    window_yield * 365.25 / 10.0
}

#[derive(Debug, Deserialize)]
struct Row {
    hotkey: String,
    stake: String,
    thirty_day_apy: Option<f64>,
    thirty_day_apy_gross: Option<f64>,
}

fn rows(body: &str) -> Vec<Row> {
    serde_json::from_str(body).unwrap()
}

fn ss58(hotkey: Hotkey) -> String {
    serde_json::to_value(hotkey)
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

fn apy_of(rows: &[Row], hotkey: Hotkey) -> (Option<f64>, Option<f64>) {
    let hotkey = ss58(hotkey);
    let row = rows.iter().find(|row| row.hotkey == hotkey).unwrap();
    (row.thirty_day_apy, row.thirty_day_apy_gross)
}

/// The body with each APY cut to 8 significant digits. The last digits of a compounded APY
/// come from `ln`, `exp`, and `powf`, which differ between the math libraries of two platforms.
fn to_eight_digits(body: &str) -> String {
    let mut rows: Vec<Value> = serde_json::from_str(body).unwrap();
    for row in &mut rows {
        for key in ["thirty_day_apy", "thirty_day_apy_gross"] {
            if let Some(apy) = row[key].as_f64() {
                row[key] = format!("{apy:.7e}").parse::<f64>().unwrap().into();
            }
        }
    }
    serde_json::to_string(&rows).unwrap()
}

#[track_caller]
fn assert_close(got: Option<f64>, want: f64) {
    let got = got.expect("a value");
    assert!(
        (got - want).abs() <= 1e-10 * want.abs(),
        "{got} is not {want}"
    );
}

/// Passes when the two agree to 10 decimal places, as the squid's `toBeCloseTo(_, 10)` does.
#[track_caller]
fn assert_ten_places(got: Option<f64>, want: f64) {
    let got = got.expect("a value");
    assert!((got - want).abs() < 5e-11, "{got} is not {want}");
}

#[tokio::test]
async fn stake_subnet_validators_matches_the_golden_body() {
    let store = seeded().await;

    let answer = get(store, "/subnets/7/validators").await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.header("content-type"), Some("application/json"));
    assert_eq!(answer.header("cache-control"), Some("public, max-age=12"));
    let rows = rows(&answer.body);
    let (net, gross) = apy_of(&rows, EARNER);
    assert_close(net, EARNER_APY);
    assert_close(gross, EARNER_APY);
    assert_eq!(apy_of(&rows, IDLE), (Some(0.0), Some(0.0)));
    assert_eq!(apy_of(&rows, FULL_TAKE), (Some(0.0), None));
    assert_eq!(apy_of(&rows, SPARSE), (None, None));
    insta::assert_snapshot!(to_eight_digits(&answer.body));
}

#[tokio::test]
async fn stake_subnet_validators_serves_the_root_apr_with_a_null_gross_at_netuid_0() {
    let store = seeded().await;

    let answer = get(store, "/subnets/0/validators").await;

    assert_eq!(answer.status, StatusCode::OK);
    let rows = rows(&answer.body);
    let (net, gross) = apy_of(&rows, ROOT_FALLING_PRICE);
    assert_ten_places(net, falling_price_root_apr());
    assert_eq!(gross, None);
    for fund in [
        ROOT_DUST_REDEMPTION,
        ROOT_EMPTIED_MID_WINDOW,
        ROOT_ZERO_NAV_MID_WINDOW,
    ] {
        assert_eq!(apy_of(&rows, fund), (None, None), "{fund:?}");
    }
    assert_eq!(rows.len(), 4);
}

#[tokio::test]
async fn stake_subnet_validators_passes_the_zod_schema() {
    let store = seeded().await;

    for path in [
        "/subnets/7/validators",
        "/subnets/0/validators",
        "/subnets/9/validators",
    ] {
        let answer = get(store.clone(), path).await;

        assert_eq!(answer.status, StatusCode::OK, "{path}");
        assert_tda_schema("subnet-validators", &answer.body);
    }
}

#[tokio::test]
async fn stake_subnet_validators_orders_by_stake_then_by_hotkey_and_drops_a_stake_of_0() {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    let above_2_pow_53 = i64::MAX;
    for (hotkey, alpha_stake) in [
        (SPARSE, 5),
        (ALICE, 5),
        (EARNER, 5),
        (IDLE, 0),
        (FULL_TAKE, above_2_pow_53),
    ] {
        stake(&mut tx, hotkey, 3, alpha_stake).await;
    }
    stake(&mut tx, YOUNG_SUBNET_EARNER, 4, 9).await;
    tx.commit().await.unwrap();

    let answer = get(store, "/subnets/3/validators").await;

    let listed: Vec<(String, String)> = rows(&answer.body)
        .into_iter()
        .map(|row| (row.hotkey, row.stake))
        .collect();
    let row = |hotkey: String, stake: &str| (hotkey, stake.to_owned());
    assert_eq!(
        listed,
        [
            row(ss58(FULL_TAKE), "9223372036854775807"),
            row(ss58(EARNER), "5"),
            row(ss58(SPARSE), "5"),
            row(ALICE_SS58.to_owned(), "5"),
        ]
    );
}

#[tokio::test]
async fn stake_subnet_validators_answers_an_empty_array_for_an_unknown_netuid() {
    let store = seeded().await;

    let answer = get(store, "/subnets/65535/validators").await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.body, "[]");
    assert_eq!(answer.header("cache-control"), Some("public, max-age=12"));
}

#[tokio::test]
async fn stake_windows_end_at_the_checkpoints() {
    let store = seeded().await;
    let before = get(store.clone(), "/subnets/7/validators").await;
    assert_close(apy_of(&rows(&before.body), EARNER).0, EARNER_APY);

    let mut tx = store.begin().await.unwrap();
    sqlx::query("UPDATE checkpoint SET last_block_ts = last_block_ts + INTERVAL '31 days'")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let epochs = get(store.clone(), "/subnets/7/validators").await;
    let baskets = get(store, "/subnets/0/validators").await;
    for hotkey in [EARNER, IDLE] {
        assert_eq!(apy_of(&rows(&epochs.body), hotkey), (None, None));
    }
    assert_eq!(
        apy_of(&rows(&baskets.body), ROOT_FALLING_PRICE),
        (None, None)
    );
}

#[tokio::test]
async fn stake_rows_newer_than_the_checkpoints_are_not_read() {
    let store = seeded().await;
    let mut tx = store.begin().await.unwrap();
    for h in 1..=7 {
        dividend(&mut tx, SPARSE, MEASURED_NETUID, h).await;
    }
    for h in 1..=5 {
        dividend(&mut tx, YOUNG_SUBNET_EARNER, YOUNG_NETUID, h).await;
    }
    snapshot(&mut tx, ROOT_FALLING_PRICE, 11, 0.45, SHARES).await;
    tx.commit().await.unwrap();

    let measured = get(store.clone(), "/subnets/7/validators").await;
    let young = get(store.clone(), "/subnets/8/validators").await;
    let root = get(store, "/subnets/0/validators").await;

    // With those rows, the sparse hotkey would have 10 epochs, the young subnet 10 epoch times,
    // and the fund an 11-day span.
    assert_eq!(apy_of(&rows(&measured.body), SPARSE), (None, None));
    assert_eq!(apy_of(&rows(&young.body), IDLE), (None, None));
    assert_ten_places(
        apy_of(&rows(&root.body), ROOT_FALLING_PRICE).0,
        falling_price_root_apr(),
    );
}
