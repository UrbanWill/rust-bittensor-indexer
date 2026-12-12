//! `GET /subnets/{netuid}/validators` and `GET /validators/{hotkey}/subnets`, on rows that hold
//! one case of the APY each.

use crate::support::{one_connection, prepared_plan};
use crate::{db, get};
use axum::http::StatusCode;
use bt_domain::{
    Apy, BasketPoint, EpochSums, EpochWindow, EpochYield, Hotkey, NetUid, RootWindow, Timestamp,
    epoch_apy, root_apr,
};
use bt_store::{EpochSpan, Stake, Store};
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use serde::Deserialize;
use serde::de::DeserializeOwned;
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
const PARTIAL_TAKE_EARNER: Hotkey = Hotkey::new([10; 32]);
const FULL_TAKE_EARNER: Hotkey = Hotkey::new([11; 32]);
const ZERO_TAKE_EARNER: Hotkey = Hotkey::new([12; 32]);
const REUSED_NETUID_EARNER: Hotkey = Hotkey::new([13; 32]);
const FIRST_SUBNET_EARNER: Hotkey = Hotkey::new([14; 32]);

/// The `//Alice` development account and its address, which no code of ours produced.
const ALICE: Hotkey = Hotkey::new([
    0xd4, 0x35, 0x93, 0xc7, 0x15, 0xfd, 0xd3, 0x1c, 0x61, 0x14, 0x1a, 0xbd, 0x04, 0xa9, 0x9f, 0xd6,
    0x82, 0x2c, 0x85, 0x58, 0x85, 0x4c, 0xcd, 0xe3, 0x9a, 0x56, 0x84, 0xe7, 0xa5, 0x6d, 0xa2, 0x7d,
]);
const ALICE_SS58: &str = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY";

const ROOT: i32 = 0;
const MEASURED_NETUID: i32 = 7;
const YOUNG_NETUID: i32 = 8;
/// A netuid whose first subnet was removed. Its second subnet was registered 12 hours before
/// the head.
const REUSED_NETUID: i32 = 9;
const REUSED_NETUID_REGISTERED: i32 = 100_000 - 12;
const FULL_TAKE_RAW: i32 = 65_535;
const PARTIAL_TAKE_RAW: i32 = 11_796;

const SHARES: i64 = 1_000_000_000_000;
const BASKET_RATE_ONE: f64 = 4_294_967_296.0;
const BASKET_RATE_STEP: i128 = (1 << 22) + 1;

/// `1.001^8766 − 1`. The earner has 12 hourly epochs of 0.1% on a subnet 12 hours old, so the
/// year holds 730.5 of its windows.
const EARNER_APY: f64 = 6_383.445_495_408_301;

/// `1.00125^8766 − 1`: the earner's APY before a take of 20%.
const EARNER_GROSS_APY: f64 = 56_990.491_525_164_8;

/// `1.001^146.1 − 1` and `1.00125^146.1 − 1`: the same 12 epochs on a subnet whose first epoch
/// is 40 days old. The window is then 30 days, and the year holds 12.175 of them.
const EARNER_APY_OVER_30_DAYS: f64 = 0.157_227_431_223_045_8;
const EARNER_GROSS_APY_OVER_30_DAYS: f64 = 0.200_227_298_655_211;

/// The `last_block_ts` of both checkpoints, on the hour. It is more than 30 days before any run
/// of this test, so a window that ended at the clock would hold no row.
fn head() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2025, 11, 12, 16, 0, 0).unwrap()
}

fn hours(from: i64, to: i64) -> Vec<i64> {
    (from..=to).collect()
}

/// Each hotkey's epochs on a subnet, as hours before the head.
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

/// Each fund's share price per daily snapshot, and the snapshot at which it holds no shares.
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

/// Every row has a stake of 1,000.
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

/// The rows of every case. The windows end at the checkpoints, so both checkpoints stand at
/// `head()`.
async fn seeded() -> Store {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();

    checkpoints(&mut tx).await;
    for netuid in [MEASURED_NETUID, YOUNG_NETUID] {
        subnet(&mut tx, netuid, 1).await;
    }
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

/// The time of `block`. The head is block 100,000, and the seed puts one block in each hour.
fn block_time(block: i32) -> DateTime<Utc> {
    head() + TimeDelta::hours(i64::from(block) - 100_000)
}

/// The subnet that holds `netuid`, registered at `registered_block` and first read there.
async fn subnet(tx: &mut PgTransaction<'_>, netuid: i32, registered_block: i32) {
    sqlx::query(
        "INSERT INTO subnet (netuid, registered_block, seen_block, seen_ts) VALUES ($1, $2, $2, $3)",
    )
    .bind(netuid)
    .bind(registered_block)
    .bind(block_time(registered_block))
    .execute(&mut **tx)
    .await
    .unwrap();
}

/// One epoch of 0.1%, `hours_after_head` hours from the head.
async fn dividend(tx: &mut PgTransaction<'_>, hotkey: Hotkey, netuid: i32, hours_after_head: i64) {
    epoch(tx, hotkey, netuid, hours_after_head, 1, 1_000).await;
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

/// The rate starts at 2^70 bits and grows by `i × (2^22 + 1)` bits in interval `i`.
fn basket_rate_at(i: usize) -> i128 {
    let i = i128::try_from(i).unwrap();
    (1 << 70) + BASKET_RATE_STEP * i * (i + 1) / 2
}

/// Each interval's new shares per rao at that interval's share price, over the 10 days the
/// snapshots span.
fn falling_price_root_apr() -> f64 {
    let window_yield: f64 = falling_share_prices()
        .iter()
        .enumerate()
        .skip(1)
        .map(|(i, price)| price * (i as i128 * BASKET_RATE_STEP) as f64 / BASKET_RATE_ONE)
        .sum();
    window_yield * 365.25 / 10.0
}

/// A row of either route. `key` is the hotkey on the subnet route and the netuid on the hotkey
/// route.
#[derive(Debug, Deserialize)]
struct Row<K> {
    #[serde(alias = "hotkey", alias = "netuid")]
    key: K,
    stake: String,
    thirty_day_apy: Option<f64>,
    thirty_day_apy_gross: Option<f64>,
}

fn rows<K: DeserializeOwned>(body: &str) -> Vec<Row<K>> {
    serde_json::from_str(body).unwrap()
}

fn ss58(hotkey: Hotkey) -> String {
    serde_json::to_value(hotkey)
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

fn subnets_of(hotkey: Hotkey) -> String {
    format!("/validators/{}/subnets", ss58(hotkey))
}

fn apy_of(rows: &[Row<String>], hotkey: Hotkey) -> (Option<f64>, Option<f64>) {
    apy_at(rows, &ss58(hotkey))
}

fn apy_at<K: PartialEq>(rows: &[Row<K>], key: &K) -> (Option<f64>, Option<f64>) {
    let row = rows.iter().find(|row| row.key == *key).unwrap();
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

/// Passes when the two agree to 10 decimal places.
#[track_caller]
fn assert_ten_places(got: Option<f64>, want: f64) {
    let got = got.expect("a value");
    assert!((got - want).abs() < 5e-11, "{got} is not {want}");
}

#[tokio::test]
async fn stake_subnet_validators_serves_null_below_10_epochs_and_for_the_gross_at_a_full_take() {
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
        .map(|row| (row.key, row.stake))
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
async fn stake_validator_subnets_serves_0_for_no_dividend_and_the_root_apr_at_netuid_0() {
    let store = seeded().await;

    let idle = get(store.clone(), &subnets_of(IDLE)).await;
    let falling = get(store.clone(), &subnets_of(ROOT_FALLING_PRICE)).await;

    assert_eq!(idle.status, StatusCode::OK);
    assert_eq!(idle.header("content-type"), Some("application/json"));
    assert_eq!(idle.header("cache-control"), Some("public, max-age=12"));
    let on = rows(&idle.body);
    assert_eq!(apy_at(&on, &MEASURED_NETUID), (Some(0.0), Some(0.0)));
    assert_eq!(apy_at(&on, &YOUNG_NETUID), (None, None));
    let (net, gross) = apy_at(&rows(&falling.body), &ROOT);
    assert_ten_places(net, falling_price_root_apr());
    assert_eq!(gross, None);
    for fund in [
        ROOT_DUST_REDEMPTION,
        ROOT_EMPTIED_MID_WINDOW,
        ROOT_ZERO_NAV_MID_WINDOW,
    ] {
        let answer = get(store.clone(), &subnets_of(fund)).await;
        assert_eq!(apy_at(&rows(&answer.body), &ROOT), (None, None), "{fund:?}");
    }
    insta::assert_snapshot!(to_eight_digits(&idle.body));
    insta::assert_snapshot!(to_eight_digits(&falling.body));
}

#[tokio::test]
async fn stake_validator_subnets_measures_each_subnet_over_its_own_window() {
    let store = seeded().await;
    let mut tx = store.begin().await.unwrap();
    let a_fifth = FULL_TAKE_RAW / 5;
    validator(&mut tx, EARNER, a_fifth).await;
    stake(&mut tx, EARNER, YOUNG_NETUID, 1_000).await;
    for h in 1..=12 {
        dividend(&mut tx, EARNER, YOUNG_NETUID, -h).await;
    }
    tx.commit().await.unwrap();

    let earner = get(store.clone(), &subnets_of(EARNER)).await;
    let full_take = get(store.clone(), &subnets_of(FULL_TAKE)).await;
    let sparse = get(store, &subnets_of(SPARSE)).await;

    let on = rows(&earner.body);
    let (net, gross) = apy_at(&on, &MEASURED_NETUID);
    assert_close(net, EARNER_APY);
    assert_close(gross, EARNER_GROSS_APY);
    let (net, gross) = apy_at(&on, &YOUNG_NETUID);
    assert_close(net, EARNER_APY_OVER_30_DAYS);
    assert_close(gross, EARNER_GROSS_APY_OVER_30_DAYS);
    assert_eq!(
        apy_at(&rows(&full_take.body), &MEASURED_NETUID),
        (Some(0.0), None)
    );
    assert_eq!(apy_at(&rows(&sparse.body), &MEASURED_NETUID), (None, None));
}

#[tokio::test]
async fn stake_validator_subnets_orders_by_stake_then_by_netuid_and_drops_a_stake_of_0() {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    let above_2_pow_53 = i64::MAX;
    for (netuid, alpha_stake) in [(5, 7), (2, 7), (ROOT, 9), (9, 0), (1, above_2_pow_53)] {
        stake(&mut tx, ALICE, netuid, alpha_stake).await;
    }
    stake(&mut tx, EARNER, 3, 8).await;
    tx.commit().await.unwrap();

    let answer = get(store, &format!("/validators/{ALICE_SS58}/subnets")).await;

    let listed: Vec<(i32, String)> = rows(&answer.body)
        .into_iter()
        .map(|row| (row.key, row.stake))
        .collect();
    let row = |netuid: i32, stake: &str| (netuid, stake.to_owned());
    assert_eq!(
        listed,
        [
            row(1, "9223372036854775807"),
            row(ROOT, "9"),
            row(2, "7"),
            row(5, "7"),
        ]
    );
}

#[tokio::test]
async fn stake_validator_subnets_answers_an_empty_array_for_a_hotkey_that_is_not_ss58_prefix_42() {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    stake(&mut tx, ALICE, MEASURED_NETUID, 1_000).await;
    tx.commit().await.unwrap();
    let alice_on_polkadot = "15oF4uVJwmo4TdGW7VfQxNLavjCXviqxT9S1MgbjMNHr6Sp5";
    let alice_with_a_bad_checksum = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQZ";
    let alice_in_hex = "0xd43593c715fdd31c61141abd04a99fd6822c8558854ccde39a5684e7a56da27d";
    let without_stake = ss58(IDLE);

    let alice = get(store.clone(), &format!("/validators/{ALICE_SS58}/subnets")).await;
    assert_eq!(
        alice.body,
        r#"[{"netuid":7,"stake":"1000","thirty_day_apy":null,"thirty_day_apy_gross":null}]"#
    );

    for hotkey in [
        alice_on_polkadot,
        alice_with_a_bad_checksum,
        alice_in_hex,
        "hotkey-idle",
        &without_stake,
    ] {
        let answer = get(store.clone(), &format!("/validators/{hotkey}/subnets")).await;

        assert_eq!(answer.status, StatusCode::OK, "{hotkey}");
        assert_eq!(answer.body, "[]", "{hotkey}");
        assert_eq!(
            answer.header("cache-control"),
            Some("public, max-age=12"),
            "{hotkey}"
        );
    }
}

/// PostgreSQL plans a prepared statement for its values on the first five runs, and may keep one
/// plan for every value from the sixth. With `hotkey = $1` alone, or with two bounds on `ts`,
/// that plan reads every hotkey's rows.
#[tokio::test]
async fn stake_hotkey_epochs_use_the_primary_key_on_each_of_seven_runs() {
    let (_, url) = db::migrated().await;
    let store = Store::connect(&url, one_connection()).await.unwrap();
    let mut tx = store.begin().await.unwrap();
    checkpoints(&mut tx).await;
    for netuid in 1..=32 {
        subnet(&mut tx, netuid, 1).await;
    }
    // The order the `epochs` job writes them in, by time.
    sqlx::query(
        "INSERT INTO epoch_dividend (ts, block_number, netuid, hotkey, dividend, stake_at_epoch) \
         SELECT $1 - e * INTERVAL '6 hours', 100000 - e, n, \
                decode(lpad(to_hex(h), 64, '0'), 'hex'), 1, 1000 \
         FROM generate_series(1, 119) e, generate_series(1, 32) n, generate_series(1, 16) h \
         ORDER BY e DESC",
    )
    .bind(head())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut tx = store.begin().await.unwrap();
    sqlx::query("ANALYZE epoch_dividend")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut hotkey = [0; 32];
    hotkey[31] = 1;
    let hotkey = Hotkey::new(hotkey);
    let stakes: Vec<Stake> = (1..=8)
        .map(|netuid| Stake {
            hotkey,
            netuid: NetUid::new(netuid),
            alpha_stake: 1_000,
            take: 0,
        })
        .collect();
    let anchor = store.checkpoint("epochs").await.unwrap();

    let sums = store
        .hotkey_epoch_sums(hotkey, &stakes, &anchor)
        .await
        .unwrap();
    assert_eq!(sums.len(), 8);
    for (_, sums) in sums {
        assert_eq!(sums.epochs.get(), 119);
    }

    let arguments = format!(
        "('\\x{}01', '{{1,2,3,4,5,6,7,8}}', '{}', 100000, 0)",
        "00".repeat(31),
        (head() - TimeDelta::days(30)).to_rfc3339(),
    );
    for run in 1..=7 {
        let plan = prepared_plan(&store, "%FROM epoch_dividend%", &arguments).await;

        // The 8 `subnet` rows may be read in any way.
        let index_scans: Vec<&str> = plan
            .lines()
            .filter(|line| line.contains("Index Scan") && !line.contains("subnet_pkey"))
            .collect();
        assert!(!index_scans.is_empty(), "run {run}:\n{plan}");
        assert!(
            index_scans
                .iter()
                .all(|scan| scan.contains("epoch_dividend_pkey")),
            "run {run}:\n{plan}"
        );
        let seq_scans: Vec<&str> = plan
            .lines()
            .filter(|line| line.contains("Seq Scan") && !line.contains("on subnet"))
            .collect();
        assert_eq!(seq_scans, [""; 0], "run {run}:\n{plan}");
    }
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
    let baskets = get(store.clone(), "/subnets/0/validators").await;
    for hotkey in [EARNER, IDLE] {
        assert_eq!(apy_of(&rows(&epochs.body), hotkey), (None, None));
    }
    assert_eq!(
        apy_of(&rows(&baskets.body), ROOT_FALLING_PRICE),
        (None, None)
    );
    for (hotkey, netuid) in [
        (EARNER, MEASURED_NETUID),
        (IDLE, MEASURED_NETUID),
        (ROOT_FALLING_PRICE, ROOT),
    ] {
        let answer = get(store.clone(), &subnets_of(hotkey)).await;
        assert_eq!(apy_at(&rows(&answer.body), &netuid), (None, None));
    }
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
    let root = get(store.clone(), "/subnets/0/validators").await;
    let sparse = get(store.clone(), &subnets_of(SPARSE)).await;
    let idle = get(store.clone(), &subnets_of(IDLE)).await;
    let earner = get(store.clone(), &subnets_of(EARNER)).await;
    let falling = get(store, &subnets_of(ROOT_FALLING_PRICE)).await;

    // The rows at or before the checkpoints are read, so a `None` below is not an empty read.
    assert_close(apy_of(&rows(&measured.body), EARNER).0, EARNER_APY);
    assert_close(apy_at(&rows(&earner.body), &MEASURED_NETUID).0, EARNER_APY);
    // With those rows, the sparse hotkey would have 10 epochs, the young subnet 10 epoch times,
    // and the fund an 11-day span.
    assert_eq!(apy_of(&rows(&measured.body), SPARSE), (None, None));
    assert_eq!(apy_of(&rows(&young.body), IDLE), (None, None));
    assert_ten_places(
        apy_of(&rows(&root.body), ROOT_FALLING_PRICE).0,
        falling_price_root_apr(),
    );
    assert_eq!(apy_at(&rows(&sparse.body), &MEASURED_NETUID), (None, None));
    assert_eq!(apy_at(&rows(&idle.body), &YOUNG_NETUID), (None, None));
    assert_ten_places(
        apy_at(&rows(&falling.body), &ROOT).0,
        falling_price_root_apr(),
    );
}

/// The rows of `seeded()`, and a netuid that two subnets held. Both hotkeys earned 1% at each of
/// the first subnet's 30 hourly epochs. On the second subnet, one of them earned 0.1% at each
/// of 12 hourly epochs, as `EARNER` did, and the other earned nothing. The oldest of the 12 is
/// at the registration block.
async fn seeded_with_a_reused_netuid() -> Store {
    let store = seeded().await;
    let mut tx = store.begin().await.unwrap();
    subnet(&mut tx, REUSED_NETUID, REUSED_NETUID_REGISTERED).await;
    for hotkey in [REUSED_NETUID_EARNER, FIRST_SUBNET_EARNER] {
        stake(&mut tx, hotkey, REUSED_NETUID, 1_000).await;
        for h in 13..=42 {
            epoch(&mut tx, hotkey, REUSED_NETUID, -h, 10, 1_000).await;
        }
    }
    for h in 1..=12 {
        dividend(&mut tx, REUSED_NETUID_EARNER, REUSED_NETUID, -h).await;
    }
    tx.commit().await.unwrap();

    store
}

#[tokio::test]
async fn stake_apys_read_only_the_epochs_of_the_subnet_that_holds_the_netuid_now() {
    let store = seeded_with_a_reused_netuid().await;

    let on_subnet = get(store.clone(), "/subnets/9/validators").await;
    let of_earner = get(store.clone(), &subnets_of(REUSED_NETUID_EARNER)).await;
    let of_first_earner = get(store.clone(), &subnets_of(FIRST_SUBNET_EARNER)).await;

    let on_subnet = rows(&on_subnet.body);
    for (net, gross) in [
        apy_of(&on_subnet, REUSED_NETUID_EARNER),
        apy_at(&rows(&of_earner.body), &REUSED_NETUID),
    ] {
        assert_close(net, EARNER_APY);
        assert_close(gross, EARNER_APY);
    }
    for apy in [
        apy_of(&on_subnet, FIRST_SUBNET_EARNER),
        apy_at(&rows(&of_first_earner.body), &REUSED_NETUID),
    ] {
        assert_eq!(apy, (Some(0.0), Some(0.0)));
    }
}

#[tokio::test]
async fn stake_sums_and_spans_count_only_the_epochs_from_the_registration_block_on() {
    let store = seeded_with_a_reused_netuid().await;
    let reused = NetUid::new(u16::try_from(REUSED_NETUID).unwrap());
    let anchor = store.checkpoint("epochs").await.unwrap();
    let stakes = store.subnet_stakes(reused).await.unwrap();
    assert_eq!(stakes.len(), 2);

    let of_subnet = store
        .subnet_epoch_sums(reused, &stakes, &anchor)
        .await
        .unwrap();
    let of_hotkey = store
        .hotkey_epoch_sums(REUSED_NETUID_EARNER, &stakes[..1], &anchor)
        .await
        .unwrap();
    let spans = store.epoch_spans(&[reused], &anchor).await.unwrap();

    for sums in [of_subnet, of_hotkey] {
        let epochs: Vec<(Hotkey, u64)> = sums
            .iter()
            .map(|((_, hotkey), sums)| (*hotkey, sums.epochs.get()))
            .collect();
        assert_eq!(epochs, [(REUSED_NETUID_EARNER, 12)]);
    }
    assert_eq!(
        spans,
        [EpochSpan {
            netuid: reused,
            measurable: true,
            first: Some(Timestamp(head() - TimeDelta::hours(12))),
        }]
    );
}

#[tokio::test]
async fn stake_apys_are_null_on_a_netuid_whose_registration_is_not_stored() {
    let store = seeded().await;
    let before = get(store.clone(), "/subnets/7/validators").await;
    assert_close(apy_of(&rows(&before.body), EARNER).0, EARNER_APY);
    let mut tx = store.begin().await.unwrap();
    sqlx::query("DELETE FROM subnet WHERE netuid = $1")
        .bind(MEASURED_NETUID)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let on_subnet = get(store.clone(), "/subnets/7/validators").await;
    let of_earner = get(store, &subnets_of(EARNER)).await;

    for hotkey in [EARNER, IDLE] {
        assert_eq!(apy_of(&rows(&on_subnet.body), hotkey), (None, None));
    }
    assert_eq!(
        apy_at(&rows(&of_earner.body), &MEASURED_NETUID),
        (None, None)
    );
}

/// The rows of `seeded()`, and three more earners on the measured subnet whose 12 epochs each
/// pay a different yield: one at a take of 18%, one at a take of 100%, and one at a take of 0
/// that had a stake of 0 at one epoch.
async fn seeded_with_uneven_epochs() -> Store {
    let store = seeded().await;
    let mut tx = store.begin().await.unwrap();
    for (nth, (hotkey, take)) in [
        (PARTIAL_TAKE_EARNER, PARTIAL_TAKE_RAW),
        (FULL_TAKE_EARNER, FULL_TAKE_RAW),
        (ZERO_TAKE_EARNER, 0),
    ]
    .into_iter()
    .enumerate()
    {
        let nth = i64::try_from(nth).unwrap() + 1;
        validator(&mut tx, hotkey, take).await;
        stake(&mut tx, hotkey, MEASURED_NETUID, 1_000).await;
        for h in 1..=12 {
            let dividend = 1_200_000 + 37_000 * h * nth;
            let stake_at_epoch = if hotkey == ZERO_TAKE_EARNER && h == 4 {
                0
            } else {
                9_000_000_000 + 250_000_000 * h
            };
            epoch(
                &mut tx,
                hotkey,
                MEASURED_NETUID,
                -h,
                dividend,
                stake_at_epoch,
            )
            .await;
        }
    }
    tx.commit().await.unwrap();

    store
}

/// One epoch on `netuid`, `hours_after_head` hours from the head.
async fn epoch(
    tx: &mut PgTransaction<'_>,
    hotkey: Hotkey,
    netuid: i32,
    hours_after_head: i64,
    dividend: i64,
    stake_at_epoch: i64,
) {
    sqlx::query(
        "INSERT INTO epoch_dividend (ts, block_number, netuid, hotkey, dividend, stake_at_epoch) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(head() + TimeDelta::hours(hours_after_head))
    .bind(100_000 + i32::try_from(hours_after_head).unwrap())
    .bind(netuid)
    .bind(hotkey.bytes().as_slice())
    .bind(dividend)
    .bind(stake_at_epoch)
    .execute(&mut **tx)
    .await
    .unwrap();
}

/// The epochs of `hotkey` on the measured subnet in the 30 days up to the head, as rows.
async fn epochs_in_the_window(store: &Store, hotkey: Hotkey) -> Vec<EpochYield> {
    let mut tx = store.begin().await.unwrap();
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT dividend, stake_at_epoch FROM epoch_dividend \
         WHERE netuid = $1 AND hotkey = $2 AND ts > $3 AND block_number <= 100000",
    )
    .bind(MEASURED_NETUID)
    .bind(hotkey.bytes().as_slice())
    .bind(head() - TimeDelta::days(30))
    .fetch_all(&mut *tx)
    .await
    .unwrap();

    rows.into_iter()
        .map(|(dividend, stake_at_epoch)| EpochYield {
            dividend: dividend.try_into().unwrap(),
            stake_at_epoch: stake_at_epoch.try_into().unwrap(),
        })
        .collect()
}

/// The snapshots of `fund` in the 30 days up to the head, as rows, oldest first.
async fn snapshots_in_the_window(store: &Store, fund: Hotkey) -> Vec<BasketPoint> {
    let mut tx = store.begin().await.unwrap();
    let rows: Vec<(DateTime<Utc>, i64, String, String)> = sqlx::query_as(
        "SELECT ts, nav_tao, shares::text, rate_bits::text FROM basket_snapshot \
         WHERE hotkey = $1 AND ts > $2 AND block_number <= 100000 ORDER BY ts",
    )
    .bind(fund.bytes().as_slice())
    .bind(head() - TimeDelta::days(30))
    .fetch_all(&mut *tx)
    .await
    .unwrap();

    rows.into_iter()
        .map(|(ts, nav_tao, shares, rate_bits)| BasketPoint {
            ts: Timestamp(ts),
            nav_tao: nav_tao.try_into().unwrap(),
            shares: shares.parse().unwrap(),
            rate_bits: rate_bits.parse().unwrap(),
        })
        .collect()
}

/// Whether an APY is the case of the APY table that a hotkey of the seed stands for.
type Case = fn(Apy) -> bool;

#[track_caller]
fn assert_same(got: Option<f64>, want: Option<f64>) {
    match want {
        Some(want) => assert_close(got, want),
        None => assert_eq!(got, None),
    }
}

/// The store sums a window's rows in SQL. Here the domain sums the same rows, read with no sum,
/// and both routes must serve its values.
#[tokio::test]
async fn stake_apys_equal_the_domain_values_of_the_same_rows() {
    let store = seeded_with_uneven_epochs().await;
    let earned_at_no_take: Case = |apy| apy.net > Some(0.0) && apy.gross == apy.net;
    let cases: [(Hotkey, i32, Case); 7] = [
        (EARNER, 0, earned_at_no_take),
        (ZERO_TAKE_EARNER, 0, earned_at_no_take),
        (PARTIAL_TAKE_EARNER, PARTIAL_TAKE_RAW, |apy| {
            apy.net > Some(0.0) && apy.gross > apy.net
        }),
        (FULL_TAKE_EARNER, FULL_TAKE_RAW, |apy| {
            apy.net > Some(0.0) && apy.gross.is_none()
        }),
        (IDLE, 0, |apy| {
            apy.net == Some(0.0) && apy.gross == Some(0.0)
        }),
        (FULL_TAKE, FULL_TAKE_RAW, |apy| {
            apy.net == Some(0.0) && apy.gross.is_none()
        }),
        (SPARSE, 0, |apy| apy.net.is_none() && apy.gross.is_none()),
    ];
    // The subnet's 12 hourly epoch times make it measurable, and its first epoch is 12 hours old.
    let (measurable, window_secs) = (true, 12 * 3_600);

    let on_subnet = rows::<String>(&get(store.clone(), "/subnets/7/validators").await.body);
    for (hotkey, take, is_the_case) in cases {
        let take = f64::from(take) / 65_535.0;
        let epochs = epochs_in_the_window(&store, hotkey).await;
        let want = epoch_apy(&EpochWindow {
            earned: EpochSums::of(&epochs, take),
            take,
            measurable,
            window_secs,
        });
        assert!(is_the_case(want), "{hotkey:?}: {want:?}");

        let of_hotkey = rows::<i32>(&get(store.clone(), &subnets_of(hotkey)).await.body);
        for (net, gross) in [
            apy_of(&on_subnet, hotkey),
            apy_at(&of_hotkey, &MEASURED_NETUID),
        ] {
            assert_same(net, want.net);
            assert_same(gross, want.gross);
        }
    }
    let stakeless_epoch = epochs_in_the_window(&store, ZERO_TAKE_EARNER).await;
    assert!(
        stakeless_epoch
            .iter()
            .any(|epoch| epoch.stake_at_epoch == 0)
    );

    let on_root = rows::<String>(&get(store.clone(), "/subnets/0/validators").await.body);
    for (fund, has_an_apr) in [
        (ROOT_FALLING_PRICE, true),
        (ROOT_DUST_REDEMPTION, false),
        (ROOT_EMPTIED_MID_WINDOW, false),
        (ROOT_ZERO_NAV_MID_WINDOW, false),
    ] {
        let snapshots = snapshots_in_the_window(&store, fund).await;
        assert_eq!(snapshots.len(), 11, "{fund:?}");
        let want = RootWindow::of(&snapshots).and_then(|window| root_apr(&window));
        assert_eq!(want.is_some(), has_an_apr, "{fund:?}: {want:?}");

        let of_fund = rows::<i32>(&get(store.clone(), &subnets_of(fund)).await.body);
        for (net, gross) in [apy_of(&on_root, fund), apy_at(&of_fund, &ROOT)] {
            assert_same(net, want);
            assert_eq!(gross, None);
        }
    }
}
