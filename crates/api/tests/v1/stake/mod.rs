mod plans;
mod subnet_stakes;
mod validator_stakes;
mod windows;
mod yields;

use crate::{db, get, support};
use axum::http::StatusCode;
use bt_domain::{Alpha, EpochWindow, Hotkey, Rao, Take, Timestamp, ToF64, epoch_apy};
use bt_store::{Store, refresh_stake_yields};
use bt_test_support::apy::{EpochYield, epoch_sums};
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sqlx::PgTransaction;

const EARNER: Hotkey = Hotkey::new([1; 32]);
const IDLE: Hotkey = Hotkey::new([2; 32]);
pub(crate) const FULL_TAKE: Hotkey = Hotkey::new([3; 32]);
const SPARSE: Hotkey = Hotkey::new([4; 32]);
const YOUNG_SUBNET_EARNER: Hotkey = Hotkey::new([5; 32]);
pub(crate) const ROOT_FALLING_PRICE: Hotkey = Hotkey::new([6; 32]);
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
const REUSED_NETUID: i32 = 9;
const UNPAID_NETUID: i32 = 10;
const BARELY_RUN_NETUID: i32 = 11;
const HEAD_BLOCK: i32 = 100_000;
const JOB_START_BLOCK: i32 = HEAD_BLOCK - 40 * 24;
const TEN_DAYS_BEFORE_HEAD: i32 = HEAD_BLOCK - 10 * 24;
const THIRTY_DAYS_SECS: u64 = 2_592_000;
const TEN_DAYS_SECS: u64 = 864_000;
const FULL_TAKE_RAW: i32 = 65_535;
const PARTIAL_TAKE_RAW: i32 = 11_796;

const SHARES: i64 = 1_000_000_000_000;
const BASKET_RATE_ONE: f64 = 4_294_967_296.0;
const BASKET_RATE_STEP: i128 = (1 << 22) + 1;

const EARNER_APY: f64 = 0.157_227_431_223_045_8;

const EARNER_GROSS_APY: f64 = 0.200_227_298_655_211;

const EARNER_APY_OVER_10_DAYS: f64 = 0.549_730_424_287_001_3;
const EARNER_GROSS_APY_OVER_10_DAYS: f64 = 0.728_982_116_195_097_9;

fn head() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2025, 11, 12, 16, 0, 0).unwrap()
}

fn hours(from: i64, to: i64) -> Vec<i64> {
    (from..=to).collect()
}

fn dividends() -> Vec<(Hotkey, i32, Vec<i64>)> {
    vec![
        (EARNER, MEASURED_NETUID, hours(1, 12)),
        (SPARSE, MEASURED_NETUID, hours(1, 3)),
        (YOUNG_SUBNET_EARNER, YOUNG_NETUID, hours(1, 5)),
    ]
}

fn falling_share_prices() -> [f64; 11] {
    std::array::from_fn(|i| 1.0 - 0.05 * i.to_f64())
}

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

pub(crate) async fn seeded() -> Store {
    seeded_at().await.0
}

pub(crate) async fn seeded_at() -> (Store, String) {
    let (store, url) = seed_at().await;
    refresh(&store).await;

    (store, url)
}

async fn seed() -> Store {
    seed_at().await.0
}

async fn seed_at() -> (Store, String) {
    let (store, url) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();

    checkpoints(&mut tx).await;
    subnet(&mut tx, MEASURED_NETUID, 1).await;
    subnet(&mut tx, YOUNG_NETUID, TEN_DAYS_BEFORE_HEAD).await;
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

    (store, url)
}

async fn refresh(store: &Store) {
    let mut tx = store.begin().await.unwrap();
    refresh_stake_yields(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
}

fn block_time(block: i32) -> DateTime<Utc> {
    head() + TimeDelta::hours(i64::from(block - HEAD_BLOCK))
}

async fn subnet(tx: &mut PgTransaction<'_>, netuid: i32, registered_block: i32) {
    let seen_block = registered_block.max(JOB_START_BLOCK);
    sqlx::query(
        "INSERT INTO subnet (netuid, registered_block, seen_block, seen_ts) VALUES ($1, $2, $3, $4)",
    )
    .bind(netuid)
    .bind(registered_block)
    .bind(seen_block)
    .bind(block_time(seen_block))
    .execute(&mut **tx)
    .await
    .unwrap();
}

async fn dividend(tx: &mut PgTransaction<'_>, hotkey: Hotkey, netuid: i32, hours_after_head: i64) {
    epoch(tx, hotkey, netuid, hours_after_head, 1, 1_000).await;
}

#[expect(
    clippy::as_conversions,
    reason = "a share price from 0 to 50 times 10^12 shares rounds to a whole number below 2^53"
)]
fn nav_tao(share_price: f64, shares: i64) -> i64 {
    (share_price * shares.to_f64()).round() as i64
}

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
    .bind(nav_tao(share_price, shares))
    .execute(&mut **tx)
    .await
    .unwrap();
}

async fn checkpoints(tx: &mut PgTransaction<'_>) {
    for worker in ["epochs", "baskets"] {
        sqlx::query(
            "INSERT INTO checkpoint \
                 (worker, start_block, start_block_ts, last_block, last_block_ts, \
                  target_block, blocks_per_sec) \
             VALUES ($1, $2, $3, 100000, $4, 100000, 0)",
        )
        .bind(worker)
        .bind(JOB_START_BLOCK)
        .bind(block_time(JOB_START_BLOCK))
        .bind(head())
        .execute(&mut **tx)
        .await
        .unwrap();
    }
}

async fn validator(tx: &mut PgTransaction<'_>, hotkey: Hotkey, take: i32) {
    sqlx::query(
        "INSERT INTO validator \
             (hotkey, take, weighted_stake, nominators, active_subnets, updated_block) \
         VALUES ($1, $2, 0, 0, 0, 1) \
         ON CONFLICT (hotkey) DO UPDATE SET take = EXCLUDED.take",
    )
    .bind(hotkey.bytes().as_slice())
    .bind(take)
    .execute(&mut **tx)
    .await
    .unwrap();
}

async fn stake(tx: &mut PgTransaction<'_>, hotkey: Hotkey, netuid: i32, alpha_stake: i64) {
    sqlx::query(
        "INSERT INTO validator \
             (hotkey, take, weighted_stake, nominators, active_subnets, updated_block) \
         VALUES ($1, 0, 0, 0, 0, 1) ON CONFLICT (hotkey) DO NOTHING",
    )
    .bind(hotkey.bytes().as_slice())
    .execute(&mut **tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO validator_subnet (hotkey, netuid, alpha_stake, updated_block) \
         VALUES ($1, $2, $3, 1)",
    )
    .bind(hotkey.bytes().as_slice())
    .bind(netuid)
    .bind(alpha_stake)
    .execute(&mut **tx)
    .await
    .unwrap();
}

fn basket_rate_at(i: usize) -> i128 {
    let i = i128::try_from(i).unwrap();
    (1 << 70) + BASKET_RATE_STEP * i * (i + 1) / 2
}

/// `baskets` job covers. The fund's snapshots span the last 10 of them.
fn falling_price_root_apr() -> f64 {
    let window_yield: f64 = falling_share_prices()
        .iter()
        .enumerate()
        .skip(1)
        .map(|(i, price)| {
            price * (i128::try_from(i).unwrap() * BASKET_RATE_STEP).to_f64() / BASKET_RATE_ONE
        })
        .sum();
    window_yield * 365.25 / 30.0
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row<K> {
    #[serde(alias = "hotkey", alias = "netuid")]
    key: K,
    stake_alpha_raw: String,
    stake_value_rao: Option<String>,
    #[serde(rename = "yield")]
    stake_yield: YieldBody,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct YieldBody {
    kind: String,
    net: Option<f64>,
    gross: Option<f64>,
    window_seconds: u64,
    points: u64,
}

#[derive(Debug, Deserialize)]
struct Listed<K> {
    data: Vec<Row<K>>,
}

fn rows<K: DeserializeOwned>(body: &str) -> Vec<Row<K>> {
    serde_json::from_str::<Listed<K>>(body).unwrap().data
}

fn ss58(hotkey: Hotkey) -> String {
    serde_json::to_value(hotkey)
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

pub(crate) fn stakes_of(hotkey: Hotkey) -> String {
    format!("/v1/validators/{}/stakes", ss58(hotkey))
}

fn yield_at<K: PartialEq>(rows: &[Row<K>], key: &K) -> YieldBody {
    let row = rows.iter().find(|row| row.key == *key).unwrap();
    row.stake_yield.clone()
}

fn apy_of(rows: &[Row<String>], hotkey: Hotkey) -> (Option<f64>, Option<f64>) {
    apy_at(rows, &ss58(hotkey))
}

fn apy_at<K: PartialEq>(rows: &[Row<K>], key: &K) -> (Option<f64>, Option<f64>) {
    let y = yield_at(rows, key);
    (y.net, y.gross)
}

fn measured_over<K: PartialEq>(rows: &[Row<K>], key: &K) -> (String, u64, u64) {
    let y = yield_at(rows, key);
    (y.kind, y.window_seconds, y.points)
}

fn apy_over(window_seconds: u64, points: u64) -> (String, u64, u64) {
    ("apy".to_owned(), window_seconds, points)
}

fn apr_over(window_seconds: u64, points: u64) -> (String, u64, u64) {
    ("apr".to_owned(), window_seconds, points)
}

/// `ln`, `exp`, and `powf` differ in their last digits between the math libraries of two
/// platforms.
fn to_eight_digits(body: &str) -> String {
    let mut body: Value = serde_json::from_str(body).unwrap();
    let rows = body.get_mut("data").unwrap().as_array_mut().unwrap();
    let values = rows
        .iter_mut()
        .filter_map(|row| row.get_mut("yield")?.as_object_mut())
        .flat_map(|stake_yield| stake_yield.iter_mut())
        .filter(|(key, _)| ["net", "gross"].contains(&key.as_str()));
    for (_, value) in values {
        if let Some(number) = value.as_f64() {
            *value = format!("{number:.7e}").parse::<f64>().unwrap().into();
        }
    }
    serde_json::to_string(&body).unwrap()
}

#[track_caller]
fn assert_close(got: Option<f64>, want: f64) {
    let got = got.expect("a value");
    assert!(
        (got - want).abs() <= 1e-10 * want.abs(),
        "{got} is not {want}"
    );
}

#[track_caller]
fn assert_ten_places(got: Option<f64>, want: f64) {
    let got = got.expect("a value");
    assert!((got - want).abs() < 5e-11, "{got} is not {want}");
}

async fn price(tx: &mut PgTransaction<'_>, netuid: i32, blocks_before_tip: i32, price: i64) {
    sqlx::query(
        "INSERT INTO subnet_price \
             (ts, block_number, netuid, price, tao_reserve, alpha_reserve, alpha_out, lifetime_volume) \
         VALUES ($1, $2, $3, $4, 1, 1, 1, 0)",
    )
    .bind(head() - TimeDelta::seconds(12 * i64::from(blocks_before_tip)))
    .bind(HEAD_BLOCK - blocks_before_tip)
    .bind(netuid)
    .bind(price)
    .execute(&mut **tx)
    .await
    .unwrap();
}

fn amounts<K: DeserializeOwned>(body: &str) -> Vec<(K, String, Option<String>)> {
    rows(body)
        .into_iter()
        .map(|row| (row.key, row.stake_alpha_raw, row.stake_value_rao))
        .collect()
}

async fn uneven_epochs(store: &Store) {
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
}

async fn unpaid_epoch(tx: &mut PgTransaction<'_>, netuid: i32, hours_after_head: i64) {
    sqlx::query(
        "INSERT INTO subnet_epoch (ts, block_number, netuid) VALUES ($1, $2, $3) \
         ON CONFLICT DO NOTHING",
    )
    .bind(head() + TimeDelta::hours(hours_after_head))
    .bind(100_000 + i32::try_from(hours_after_head).unwrap())
    .bind(netuid)
    .execute(&mut **tx)
    .await
    .unwrap();
}

async fn epoch(
    tx: &mut PgTransaction<'_>,
    hotkey: Hotkey,
    netuid: i32,
    hours_after_head: i64,
    dividend: i64,
    stake_at_epoch: i64,
) {
    unpaid_epoch(tx, netuid, hours_after_head).await;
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

async fn epochs_in_the_30_days_to(store: &Store, hotkey: Hotkey, hours: i32) -> Vec<EpochYield> {
    let mut tx = store.begin().await.unwrap();
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT dividend, stake_at_epoch FROM epoch_dividend \
         WHERE netuid = $1 AND hotkey = $2 AND ts > $3 AND block_number <= $4",
    )
    .bind(MEASURED_NETUID)
    .bind(hotkey.bytes().as_slice())
    .bind(block_time(HEAD_BLOCK + hours) - TimeDelta::days(30))
    .bind(HEAD_BLOCK + hours)
    .fetch_all(&mut *tx)
    .await
    .unwrap();

    rows.into_iter()
        .map(|(dividend, stake_at_epoch)| EpochYield {
            dividend: Alpha::new(dividend.try_into().unwrap()),
            stake_at_epoch: Alpha::new(stake_at_epoch.try_into().unwrap()),
        })
        .collect()
}

#[track_caller]
fn assert_same(got: Option<f64>, want: Option<f64>) {
    match want {
        Some(want) => assert_close(got, want),
        None => assert_eq!(got, None),
    }
}
