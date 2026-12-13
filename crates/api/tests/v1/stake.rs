//! `GET /v1/subnets/{netuid}/stakes` and `GET /v1/validators/{hotkey}/stakes`, on rows that hold
//! one case of the yield each.

use crate::support::{one_connection, prepared_plan};
use crate::{db, get, support};
use axum::http::StatusCode;
use bt_domain::{
    Alpha, BlockNumber, EpochWindow, Hotkey, NetUid, Rao, Take, Timestamp, ToF64, Yield, epoch_apy,
    root_apr,
};
use bt_store::{Page, Store, refresh_stake_yields};
use bt_test_support::apy::{BasketPoint, EpochYield, epoch_sums, root_window};
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sqlx::{Connection, PgConnection, PgTransaction};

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
/// A subnet registered 10 days before the head, after the jobs started.
const YOUNG_NETUID: i32 = 8;
/// A netuid whose first subnet was removed. Its second subnet was registered 10 days before
/// the head.
const REUSED_NETUID: i32 = 9;
/// A subnet that ran 10 epochs and paid no hotkey at any of them.
const UNPAID_NETUID: i32 = 10;
/// A subnet that ran 9 such epochs.
const BARELY_RUN_NETUID: i32 = 11;
const HEAD_BLOCK: i32 = 100_000;
/// Both jobs started 40 days before the head.
const JOB_START_BLOCK: i32 = HEAD_BLOCK - 40 * 24;
const TEN_DAYS_BEFORE_HEAD: i32 = HEAD_BLOCK - 10 * 24;
const THIRTY_DAYS_SECS: u64 = 2_592_000;
const TEN_DAYS_SECS: u64 = 864_000;
const FULL_TAKE_RAW: i32 = 65_535;
const PARTIAL_TAKE_RAW: i32 = 11_796;

const SHARES: i64 = 1_000_000_000_000;
const BASKET_RATE_ONE: f64 = 4_294_967_296.0;
const BASKET_RATE_STEP: i128 = (1 << 22) + 1;

/// `1.001^146.1 − 1`. The earner has 12 epochs of 0.1% in a span of 30 days, so the year holds
/// 12.175 of its spans.
const EARNER_APY: f64 = 0.157_227_431_223_045_8;

/// `1.00125^146.1 − 1`: the earner's APY before a take of 20%.
const EARNER_GROSS_APY: f64 = 0.200_227_298_655_211;

/// `1.001^438.3 − 1` and `1.00125^438.3 − 1`: the same 12 epochs on a subnet registered 10 days
/// before the head. The year holds 36.525 spans of 10 days.
const EARNER_APY_OVER_10_DAYS: f64 = 0.549_730_424_287_001_3;
const EARNER_GROSS_APY_OVER_10_DAYS: f64 = 0.728_982_116_195_097_9;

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
    ]
}

fn falling_share_prices() -> [f64; 11] {
    std::array::from_fn(|i| 1.0 - 0.05 * i.to_f64())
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

/// The rows of every case, with the sums of the yields stored as the `epochs` job stores them.
pub(crate) async fn seeded() -> Store {
    seeded_at().await.0
}

/// `seeded`, with the URL of its database, for a test that opens a pool of its own on it.
pub(crate) async fn seeded_at() -> (Store, String) {
    let (store, url) = seed_at().await;
    refresh(&store).await;

    (store, url)
}

/// The rows of every case. The spans end at the checkpoints, so both checkpoints stand at
/// `head()`. Both jobs started 40 days before it, so a span is 30 days, except on the young
/// subnet, where it is 10.
///
/// The sums of the yields are not stored yet. The `epochs` job writes the dividends of an epoch
/// with the epoch, so a seed adds every dividend of an epoch before it calls `refresh`.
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

/// Brings the stored sums of the yields up to the `epochs` checkpoint, as each commit of the
/// `epochs` job does after it writes its rows.
async fn refresh(store: &Store) {
    let mut tx = store.begin().await.unwrap();
    refresh_stake_yields(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
}

/// Moves the `epochs` checkpoint to the block `hours` hours after the head, as a commit of that
/// block does.
async fn commit_epochs_at(store: &Store, hours: i32) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "UPDATE checkpoint SET last_block = $1, last_block_ts = $2 WHERE worker = 'epochs'",
    )
    .bind(HEAD_BLOCK + hours)
    .bind(block_time(HEAD_BLOCK + hours))
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    refresh(store).await;
}

/// The time of `block`. The head is block 100,000, and the seed puts one block in each hour.
fn block_time(block: i32) -> DateTime<Utc> {
    head() + TimeDelta::hours(i64::from(block - HEAD_BLOCK))
}

/// The subnet that holds `netuid`, registered at `registered_block`. The `epochs` job read the
/// registration at that block, or at its own first block when the subnet is older.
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

/// One epoch of 0.1%, `hours_after_head` hours from the head.
async fn dividend(tx: &mut PgTransaction<'_>, hotkey: Hotkey, netuid: i32, hours_after_head: i64) {
    epoch(tx, hotkey, netuid, hours_after_head, 1, 1_000).await;
}

/// The NAV of `shares` at `share_price`, in rao.
#[expect(
    clippy::as_conversions,
    reason = "a share price from 0 to 50 times 10^12 shares rounds to a whole number below 2^53"
)]
fn nav_tao(share_price: f64, shares: i64) -> i64 {
    (share_price * shares.to_f64()).round() as i64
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
    .bind(nav_tao(share_price, shares))
    .execute(&mut **tx)
    .await
    .unwrap();
}

/// Both jobs started at `JOB_START_BLOCK` and have committed block 100,000, whose time is
/// `head()`.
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

/// Writes a stake, and a validator with a take of 0 for a hotkey that has none.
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

/// The rate starts at 2^70 bits and grows by `i × (2^22 + 1)` bits in interval `i`.
fn basket_rate_at(i: usize) -> i128 {
    let i = i128::try_from(i).unwrap();
    (1 << 70) + BASKET_RATE_STEP * i * (i + 1) / 2
}

/// Each interval's new shares per rao at that interval's share price, over the 30 days the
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

/// A row of either route. `key` is the hotkey on the subnet route and the netuid on the hotkey
/// route.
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

/// The rows in the `data` of the body.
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

/// The net and the gross yield of `hotkey`'s row.
fn apy_of(rows: &[Row<String>], hotkey: Hotkey) -> (Option<f64>, Option<f64>) {
    apy_at(rows, &ss58(hotkey))
}

fn apy_at<K: PartialEq>(rows: &[Row<K>], key: &K) -> (Option<f64>, Option<f64>) {
    let y = yield_at(rows, key);
    (y.net, y.gross)
}

/// The kind, the seconds of the span, and the points of the row's yield.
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

/// The body with each yield cut to 8 significant digits. The last digits of a compounded APY
/// come from `ln`, `exp`, and `powf`, which differ between the math libraries of two platforms.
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

/// Passes when the two agree to 10 decimal places.
#[track_caller]
fn assert_ten_places(got: Option<f64>, want: f64) {
    let got = got.expect("a value");
    assert!((got - want).abs() < 5e-11, "{got} is not {want}");
}

#[tokio::test]
async fn subnet_stakes_serves_null_below_10_epochs_and_for_the_gross_at_a_full_take() {
    let store = seeded().await;

    let answer = get(store, "/v1/subnets/7/stakes").await;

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
    for (hotkey, points) in [(EARNER, 12), (IDLE, 0), (FULL_TAKE, 0), (SPARSE, 3)] {
        assert_eq!(
            measured_over(&rows, &ss58(hotkey)),
            apy_over(THIRTY_DAYS_SECS, points),
            "{hotkey:?}"
        );
    }
    insta::assert_snapshot!(to_eight_digits(&answer.body));
}

#[tokio::test]
async fn subnet_stakes_serves_the_root_apr_with_a_null_gross_at_netuid_0() {
    let store = seeded().await;

    let answer = get(store, "/v1/subnets/0/stakes").await;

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
    for row in &rows {
        assert_eq!(
            measured_over(&rows, &row.key),
            apr_over(THIRTY_DAYS_SECS, 11)
        );
    }
    assert_eq!(rows.len(), 4);
}

/// The price of `netuid` in rao per whole alpha, at the block `blocks_before_tip` before the
/// newest block of `subnet_price`.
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

/// A row of either route as its key, its `stake_alpha_raw`, and its `stake_value_rao`.
fn amounts<K: DeserializeOwned>(body: &str) -> Vec<(K, String, Option<String>)> {
    rows(body)
        .into_iter()
        .map(|row| (row.key, row.stake_alpha_raw, row.stake_value_rao))
        .collect()
}

/// Subnet 3 is at 2.5 TAO per alpha at the newest block, and was at 9 TAO a block before. A
/// stake of 5 raw alpha is worth 12.5 rao, which is 12 whole rao.
#[tokio::test]
async fn subnet_stakes_orders_by_stake_then_by_hotkey() {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    let above_2_pow_53 = i64::MAX;
    for (hotkey, alpha_stake) in [
        (SPARSE, 5),
        (ALICE, 5),
        (EARNER, 5),
        (FULL_TAKE, above_2_pow_53),
    ] {
        stake(&mut tx, hotkey, 3, alpha_stake).await;
    }
    stake(&mut tx, YOUNG_SUBNET_EARNER, 4, 9).await;
    price(&mut tx, 3, 0, 2_500_000_000).await;
    price(&mut tx, 3, 1, 9_000_000_000).await;
    price(&mut tx, 4, 0, 7_000_000_000).await;
    tx.commit().await.unwrap();

    let answer = get(store, "/v1/subnets/3/stakes").await;

    let row = |hotkey: String, stake: &str, value: &str| {
        (hotkey, stake.to_owned(), Some(value.to_owned()))
    };
    assert_eq!(
        amounts::<String>(&answer.body),
        [
            row(
                ss58(FULL_TAKE),
                "9223372036854775807",
                "23058430092136939517"
            ),
            row(ss58(EARNER), "5", "12"),
            row(ss58(SPARSE), "5", "12"),
            row(ALICE_SS58.to_owned(), "5", "12"),
        ]
    );
}

/// Three stakes of 5 tie, and the second page starts inside the tie.
#[tokio::test]
async fn subnet_stakes_pages_follow_the_cursor_through_equal_stakes() {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    for (hotkey, alpha_stake) in [
        (SPARSE, 5),
        (ALICE, 5),
        (EARNER, 5),
        (YOUNG_SUBNET_EARNER, 2),
        (FULL_TAKE, i64::MAX),
    ] {
        stake(&mut tx, hotkey, 3, alpha_stake).await;
    }
    stake(&mut tx, IDLE, 4, 5).await;
    tx.commit().await.unwrap();
    let app = bt_api::router(support::state(store, bt_api::ApiConfig::default()));

    let pages = support::pages(app.clone(), "/v1/subnets/3/stakes?limit=2").await;
    let whole = support::pages(app.clone(), "/v1/subnets/3/stakes").await;
    let of_validators = support::get(app, "/v1/subnets/3/stakes?cursor=0200000001").await;

    let hotkeys: Vec<Vec<String>> = pages
        .iter()
        .map(|page| {
            let hotkeys = page
                .iter()
                .map(|row| row.get("hotkey").unwrap().as_str().unwrap());
            hotkeys.map(str::to_owned).collect()
        })
        .collect();
    assert_eq!(
        hotkeys,
        [
            vec![ss58(FULL_TAKE), ss58(EARNER)],
            vec![ss58(SPARSE), ALICE_SS58.to_owned()],
            vec![ss58(YOUNG_SUBNET_EARNER)],
        ]
    );
    assert_eq!(whole.len(), 1);
    assert_eq!(whole.concat(), pages.concat());
    assert_eq!(of_validators.status, StatusCode::BAD_REQUEST);
}

/// An empty list of stakes answers 404 when `GET /v1/subnets/{netuid}` does: the netuid has no
/// pool at the newest block of `subnet_price`. Netuid 12 has a pool and no stake. 13 had a pool
/// five blocks before the newest one, and has none now. Root has no pool and always exists.
#[tokio::test]
async fn subnet_stakes_answers_404_for_a_netuid_with_no_stake_and_no_pool() {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    price(&mut tx, 12, 0, 1_000).await;
    price(&mut tx, 13, 5, 1_000).await;
    tx.commit().await.unwrap();
    let past_every_stake = format!("030000000000000001{}", "01".repeat(32));

    for path in [
        "/v1/subnets/12/stakes".to_owned(),
        "/v1/subnets/0/stakes".to_owned(),
        format!("/v1/subnets/12/stakes?cursor={past_every_stake}"),
    ] {
        let answer = get(store.clone(), &path).await;

        assert_eq!(answer.status, StatusCode::OK, "{path}");
        assert!(support::data(&answer.body).is_empty(), "{}", answer.body);
        assert!(answer.header("etag").is_some(), "{path}");
    }
    for path in [
        "/v1/subnets/13/stakes".to_owned(),
        "/v1/subnets/65535/stakes".to_owned(),
        format!("/v1/subnets/13/stakes?cursor={past_every_stake}"),
    ] {
        let answer = get(store.clone(), &path).await;

        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(
            answer.body,
            r#"{"detail":"subnet not found","status":404,"title":"Not Found","type":"/problems/not-found"}"#,
            "{path}"
        );
        assert_eq!(answer.header("etag"), None, "{path}");
    }
}

/// A subnet with stake is served without a pool, as on these seeded rows, which hold no price.
#[tokio::test]
async fn subnet_stakes_serves_the_stakes_of_a_subnet_with_no_pool() {
    let store = seeded().await;

    let answer = get(store, "/v1/subnets/7/stakes").await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(support::data(&answer.body).len(), 4, "{}", answer.body);
}

#[tokio::test]
async fn validator_stakes_serves_0_for_no_dividend_and_the_root_apr_at_netuid_0() {
    let store = seeded().await;

    let idle = get(store.clone(), &stakes_of(IDLE)).await;
    let falling = get(store.clone(), &stakes_of(ROOT_FALLING_PRICE)).await;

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
        let answer = get(store.clone(), &stakes_of(fund)).await;
        assert_eq!(apy_at(&rows(&answer.body), &ROOT), (None, None), "{fund:?}");
    }
    insta::assert_snapshot!(to_eight_digits(&idle.body));
    insta::assert_snapshot!(to_eight_digits(&falling.body));
}

/// The measured subnet is older than the jobs, so its span is the 30 days. The young subnet was
/// registered after the jobs started, so its span starts at its registration.
#[tokio::test]
async fn validator_stakes_measures_a_young_subnet_from_its_registration() {
    let store = seed().await;
    let mut tx = store.begin().await.unwrap();
    let a_fifth = FULL_TAKE_RAW / 5;
    validator(&mut tx, EARNER, a_fifth).await;
    stake(&mut tx, EARNER, YOUNG_NETUID, 1_000).await;
    for h in 1..=12 {
        dividend(&mut tx, EARNER, YOUNG_NETUID, -h).await;
    }
    tx.commit().await.unwrap();
    refresh(&store).await;

    let earner = get(store.clone(), &stakes_of(EARNER)).await;
    let full_take = get(store.clone(), &stakes_of(FULL_TAKE)).await;
    let sparse = get(store, &stakes_of(SPARSE)).await;

    let on = rows(&earner.body);
    let (net, gross) = apy_at(&on, &MEASURED_NETUID);
    assert_close(net, EARNER_APY);
    assert_close(gross, EARNER_GROSS_APY);
    assert_eq!(
        measured_over(&on, &MEASURED_NETUID),
        apy_over(THIRTY_DAYS_SECS, 12)
    );
    let (net, gross) = apy_at(&on, &YOUNG_NETUID);
    assert_close(net, EARNER_APY_OVER_10_DAYS);
    assert_close(gross, EARNER_GROSS_APY_OVER_10_DAYS);
    assert_eq!(
        measured_over(&on, &YOUNG_NETUID),
        apy_over(TEN_DAYS_SECS, 12)
    );
    assert_eq!(
        apy_at(&rows(&full_take.body), &MEASURED_NETUID),
        (Some(0.0), None)
    );
    assert_eq!(apy_at(&rows(&sparse.body), &MEASURED_NETUID), (None, None));
}

/// The order is by value, not by raw alpha. The stake on subnet 1 is the largest in alpha and
/// in value. The stakes on subnets 2 and 5 hold 7 raw alpha at 3 TAO per alpha, which is 21 rao
/// and more than the 9 rao on root, where the stake is its own value. Subnet 6 has a price a
/// block before the newest one and none at it, so its stake has no value and comes last.
#[tokio::test]
async fn validator_stakes_orders_by_value_then_by_netuid_with_an_unpriced_stake_last() {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    let above_2_pow_53 = i64::MAX;
    for (netuid, alpha_stake) in [(6, 100), (5, 7), (2, 7), (ROOT, 9), (1, above_2_pow_53)] {
        stake(&mut tx, ALICE, netuid, alpha_stake).await;
    }
    stake(&mut tx, EARNER, 3, 8).await;
    for (netuid, blocks_before_tip, rao_per_alpha) in [
        (1, 0, 1),
        (2, 0, 3_000_000_000),
        (5, 0, 3_000_000_000),
        (6, 1, 5_000_000_000),
    ] {
        price(&mut tx, netuid, blocks_before_tip, rao_per_alpha).await;
    }
    tx.commit().await.unwrap();

    let answer = get(store, &format!("/v1/validators/{ALICE_SS58}/stakes")).await;

    let row = |netuid: i32, stake: &str, value: Option<&str>| {
        (netuid, stake.to_owned(), value.map(str::to_owned))
    };
    assert_eq!(
        amounts::<i32>(&answer.body),
        [
            row(1, "9223372036854775807", Some("9223372036")),
            row(2, "7", Some("21")),
            row(5, "7", Some("21")),
            row(ROOT, "9", Some("9")),
            row(6, "100", None),
        ]
    );
}

#[tokio::test]
async fn validator_stakes_answers_400_for_a_malformed_hotkey_and_404_for_an_unknown_one() {
    let (store, _) = db::migrated().await;
    let mut tx = store.begin().await.unwrap();
    stake(&mut tx, ALICE, MEASURED_NETUID, 1_000).await;
    validator(&mut tx, IDLE, 0).await;
    tx.commit().await.unwrap();
    let alice_on_polkadot = "15oF4uVJwmo4TdGW7VfQxNLavjCXviqxT9S1MgbjMNHr6Sp5";
    let alice_with_a_bad_checksum = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQZ";
    let alice_in_hex = "0xd43593c715fdd31c61141abd04a99fd6822c8558854ccde39a5684e7a56da27d";
    let without_stake = ss58(IDLE);

    let alice = get(
        store.clone(),
        &format!("/v1/validators/{ALICE_SS58}/stakes"),
    )
    .await;
    assert_eq!(
        alice.body,
        concat!(
            r#"{"data":[{"netuid":7,"stake_alpha_raw":"1000","stake_value_rao":null,"yield":{"kind":"apy","net":null,"gross":null,"window_seconds":0,"points":0}}],"#,
            r#""as_of":{"block":null,"time":null,"sources":{"baskets":null,"epochs":null,"prices":null,"validators":null}},"#,
            r#""next_cursor":null}"#
        )
    );

    for hotkey in [
        alice_on_polkadot,
        alice_with_a_bad_checksum,
        alice_in_hex,
        "hotkey-idle",
    ] {
        let answer = get(store.clone(), &format!("/v1/validators/{hotkey}/stakes")).await;

        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{hotkey}");
        assert_eq!(
            answer.header("content-type"),
            Some("application/problem+json"),
            "{hotkey}"
        );
        assert_eq!(
            answer.body,
            r#"{"detail":"the hotkey is not an SS58 address with prefix 42","invalid_params":[{"name":"hotkey","reason":"the hotkey is not an SS58 address with prefix 42"}],"status":400,"title":"Bad Request","type":"/problems/invalid-parameter"}"#,
            "{hotkey}"
        );
        assert_eq!(answer.header("cache-control"), None, "{hotkey}");
        assert_eq!(answer.header("etag"), None, "{hotkey}");
    }

    let answer = get(
        store.clone(),
        &format!("/v1/validators/{without_stake}/stakes"),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK);
    assert!(support::data(&answer.body).is_empty(), "{}", answer.body);
    assert_eq!(answer.header("cache-control"), Some("public, max-age=12"));
    assert!(answer.header("etag").is_some());

    let unknown = ss58(SPARSE);
    let answer = get(store, &format!("/v1/validators/{unknown}/stakes")).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert_eq!(
        answer.body,
        r#"{"detail":"validator not found","status":404,"title":"Not Found","type":"/problems/not-found"}"#
    );
    assert_eq!(answer.header("etag"), None);
}

#[tokio::test]
async fn stake_windows_end_at_the_checkpoints() {
    let store = seeded().await;
    let before = get(store.clone(), "/v1/subnets/7/stakes").await;
    assert_close(apy_of(&rows(&before.body), EARNER).0, EARNER_APY);

    let mut tx = store.begin().await.unwrap();
    sqlx::query("UPDATE checkpoint SET last_block_ts = last_block_ts + INTERVAL '31 days'")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    refresh(&store).await;

    let epochs = get(store.clone(), "/v1/subnets/7/stakes").await;
    let baskets = get(store.clone(), "/v1/subnets/0/stakes").await;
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
        let answer = get(store.clone(), &stakes_of(hotkey)).await;
        assert_eq!(apy_at(&rows(&answer.body), &netuid), (None, None));
    }
}

#[tokio::test]
async fn stake_rows_newer_than_the_checkpoints_do_not_count() {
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
    refresh(&store).await;

    let measured = get(store.clone(), "/v1/subnets/7/stakes").await;
    let young = get(store.clone(), "/v1/subnets/8/stakes").await;
    let root = get(store.clone(), "/v1/subnets/0/stakes").await;
    let sparse = get(store.clone(), &stakes_of(SPARSE)).await;
    let idle = get(store.clone(), &stakes_of(IDLE)).await;
    let earner = get(store.clone(), &stakes_of(EARNER)).await;
    let falling = get(store, &stakes_of(ROOT_FALLING_PRICE)).await;

    // The rows at or before the checkpoints count, so a `None` below is not an empty sum.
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
/// the first subnet's 30 hourly epochs, which ended an hour before the second subnet was
/// registered. On the second subnet, one of them earned 0.1% at each of 12 hourly epochs, as
/// `EARNER` did, and the other earned nothing.
async fn seeded_with_a_reused_netuid() -> Store {
    let store = seed().await;
    let mut tx = store.begin().await.unwrap();
    subnet(&mut tx, REUSED_NETUID, TEN_DAYS_BEFORE_HEAD).await;
    for hotkey in [REUSED_NETUID_EARNER, FIRST_SUBNET_EARNER] {
        stake(&mut tx, hotkey, REUSED_NETUID, 1_000).await;
        for h in 241..=270 {
            epoch(&mut tx, hotkey, REUSED_NETUID, -h, 10, 1_000).await;
        }
    }
    for h in 1..=12 {
        dividend(&mut tx, REUSED_NETUID_EARNER, REUSED_NETUID, -h).await;
    }
    tx.commit().await.unwrap();
    refresh(&store).await;

    store
}

#[tokio::test]
async fn stake_yields_read_only_the_epochs_of_the_subnet_that_holds_the_netuid_now() {
    let store = seeded_with_a_reused_netuid().await;

    let on_subnet = get(store.clone(), "/v1/subnets/9/stakes").await;
    let of_earner = get(store.clone(), &stakes_of(REUSED_NETUID_EARNER)).await;
    let of_first_earner = get(store.clone(), &stakes_of(FIRST_SUBNET_EARNER)).await;

    let on_subnet = rows(&on_subnet.body);
    let of_earner = rows(&of_earner.body);
    let of_first_earner = rows(&of_first_earner.body);
    for (net, gross) in [
        apy_of(&on_subnet, REUSED_NETUID_EARNER),
        apy_at(&of_earner, &REUSED_NETUID),
    ] {
        assert_close(net, EARNER_APY_OVER_10_DAYS);
        assert_close(gross, EARNER_APY_OVER_10_DAYS);
    }
    for apy in [
        apy_of(&on_subnet, FIRST_SUBNET_EARNER),
        apy_at(&of_first_earner, &REUSED_NETUID),
    ] {
        assert_eq!(apy, (Some(0.0), Some(0.0)));
    }
    for (measured, points) in [
        (measured_over(&on_subnet, &ss58(REUSED_NETUID_EARNER)), 12),
        (measured_over(&of_earner, &REUSED_NETUID), 12),
        (measured_over(&on_subnet, &ss58(FIRST_SUBNET_EARNER)), 0),
        (measured_over(&of_first_earner, &REUSED_NETUID), 0),
    ] {
        assert_eq!(measured, apy_over(TEN_DAYS_SECS, points));
    }
}

/// A subnet whose epochs paid no hotkey still ran them. Ten of them make it measurable, so a
/// stake on it earned nothing, which is a 0. Nine do not, and the value is unknown.
#[tokio::test]
async fn stake_yields_are_0_on_a_subnet_whose_10_epochs_paid_no_hotkey() {
    let store = seeded().await;
    let mut tx = store.begin().await.unwrap();
    for (netuid, epochs) in [(UNPAID_NETUID, 10), (BARELY_RUN_NETUID, 9)] {
        subnet(&mut tx, netuid, 1).await;
        stake(&mut tx, IDLE, netuid, 1_000).await;
        for h in 1..=epochs {
            unpaid_epoch(&mut tx, netuid, -h).await;
        }
    }
    tx.commit().await.unwrap();
    refresh(&store).await;

    let on_unpaid = rows(&get(store.clone(), "/v1/subnets/10/stakes").await.body);
    let on_barely_run = rows(&get(store.clone(), "/v1/subnets/11/stakes").await.body);
    let of_idle = rows(&get(store, &stakes_of(IDLE)).await.body);

    assert_eq!(apy_of(&on_unpaid, IDLE), (Some(0.0), Some(0.0)));
    assert_eq!(apy_at(&of_idle, &UNPAID_NETUID), (Some(0.0), Some(0.0)));
    assert_eq!(apy_of(&on_barely_run, IDLE), (None, None));
    assert_eq!(apy_at(&of_idle, &BARELY_RUN_NETUID), (None, None));
    for measured in [
        measured_over(&on_unpaid, &ss58(IDLE)),
        measured_over(&on_barely_run, &ss58(IDLE)),
    ] {
        assert_eq!(measured, apy_over(THIRTY_DAYS_SECS, 0));
    }
}

/// The first subnet's sums are stored when its netuid goes to a new subnet. The commit that
/// stores the new registration drops them, before the new subnet has run an epoch.
#[tokio::test]
async fn stake_yields_of_a_removed_subnet_are_dropped_when_its_netuid_is_registered_again() {
    let store = seeded().await;
    let mut tx = store.begin().await.unwrap();
    subnet(&mut tx, REUSED_NETUID, 1).await;
    for hotkey in [REUSED_NETUID_EARNER, FIRST_SUBNET_EARNER] {
        stake(&mut tx, hotkey, REUSED_NETUID, 1_000).await;
        for h in 241..=270 {
            epoch(&mut tx, hotkey, REUSED_NETUID, -h, 10, 1_000).await;
        }
    }
    tx.commit().await.unwrap();
    refresh(&store).await;
    let on_first_subnet = rows(&get(store.clone(), "/v1/subnets/9/stakes").await.body);
    for hotkey in [REUSED_NETUID_EARNER, FIRST_SUBNET_EARNER] {
        // `1.01^(30 × 12.175) − 1`.
        assert_close(apy_of(&on_first_subnet, hotkey).0, 36.877_540_751_204_215);
        assert_eq!(
            measured_over(&on_first_subnet, &ss58(hotkey)),
            apy_over(THIRTY_DAYS_SECS, 30)
        );
    }

    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "UPDATE subnet SET registered_block = $1, seen_block = $1, seen_ts = $2 WHERE netuid = $3",
    )
    .bind(TEN_DAYS_BEFORE_HEAD)
    .bind(block_time(TEN_DAYS_BEFORE_HEAD))
    .bind(REUSED_NETUID)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    refresh(&store).await;

    let on_second_subnet = rows(&get(store.clone(), "/v1/subnets/9/stakes").await.body);
    let of_earner = rows(&get(store, &stakes_of(REUSED_NETUID_EARNER)).await.body);
    for hotkey in [REUSED_NETUID_EARNER, FIRST_SUBNET_EARNER] {
        assert_eq!(apy_of(&on_second_subnet, hotkey), (None, None));
        assert_eq!(
            measured_over(&on_second_subnet, &ss58(hotkey)),
            apy_over(TEN_DAYS_SECS, 0)
        );
    }
    assert_eq!(apy_at(&of_earner, &REUSED_NETUID), (None, None));
    assert_eq!(
        measured_over(&of_earner, &REUSED_NETUID),
        apy_over(TEN_DAYS_SECS, 0)
    );
}

/// The time of a registration normally keeps the first subnet's epochs out by itself. Here the
/// stored time is as old as the job, so the span is the whole 30 days and holds the epochs of
/// both subnets. Only the block bound keeps the first subnet's epochs out.
#[tokio::test]
async fn stake_sums_count_only_the_epochs_from_the_registration_block_on() {
    let store = seeded_with_a_reused_netuid().await;
    let mut tx = store.begin().await.unwrap();
    sqlx::query("UPDATE subnet SET seen_ts = $1 WHERE netuid = $2")
        .bind(block_time(JOB_START_BLOCK))
        .bind(REUSED_NETUID)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    refresh(&store).await;

    let on_subnet = rows(&get(store.clone(), "/v1/subnets/9/stakes").await.body);
    let of_earner = rows(&get(store, &stakes_of(REUSED_NETUID_EARNER)).await.body);

    assert_close(apy_of(&on_subnet, REUSED_NETUID_EARNER).0, EARNER_APY);
    assert_eq!(
        apy_of(&on_subnet, FIRST_SUBNET_EARNER),
        (Some(0.0), Some(0.0))
    );
    for (measured, points) in [
        (measured_over(&on_subnet, &ss58(REUSED_NETUID_EARNER)), 12),
        (measured_over(&of_earner, &REUSED_NETUID), 12),
        (measured_over(&on_subnet, &ss58(FIRST_SUBNET_EARNER)), 0),
    ] {
        assert_eq!(measured, apy_over(THIRTY_DAYS_SECS, points));
    }
}

#[tokio::test]
async fn stake_yields_are_null_on_a_netuid_whose_registration_is_not_stored() {
    let store = seeded().await;
    let before = get(store.clone(), "/v1/subnets/7/stakes").await;
    assert_close(apy_of(&rows(&before.body), EARNER).0, EARNER_APY);
    let mut tx = store.begin().await.unwrap();
    sqlx::query("DELETE FROM subnet WHERE netuid = $1")
        .bind(MEASURED_NETUID)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let on_subnet = rows(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
    let of_earner = rows(&get(store, &stakes_of(EARNER)).await.body);

    for hotkey in [EARNER, IDLE] {
        assert_eq!(apy_of(&on_subnet, hotkey), (None, None));
        assert_eq!(measured_over(&on_subnet, &ss58(hotkey)), apy_over(0, 0));
    }
    assert_eq!(apy_at(&of_earner, &MEASURED_NETUID), (None, None));
    assert_eq!(measured_over(&of_earner, &MEASURED_NETUID), apy_over(0, 0));
}

/// A checkpoint row from before `start_block_ts` existed has no start time when its job stored
/// no row to take it from. The span is then unknown, and the routes still answer.
#[tokio::test]
async fn stake_yields_are_null_while_the_start_time_of_the_job_is_unknown() {
    let store = seeded().await;
    let mut tx = store.begin().await.unwrap();
    sqlx::query("UPDATE checkpoint SET start_block_ts = NULL")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let on_subnet = get(store.clone(), "/v1/subnets/7/stakes").await;
    let on_root = get(store, "/v1/subnets/0/stakes").await;

    assert_eq!(on_subnet.status, StatusCode::OK);
    assert_eq!(on_root.status, StatusCode::OK);
    let (on_subnet, on_root) = (rows(&on_subnet.body), rows(&on_root.body));
    assert_eq!(apy_of(&on_subnet, EARNER), (None, None));
    assert_eq!(measured_over(&on_subnet, &ss58(EARNER)), apy_over(0, 0));
    assert_eq!(apy_of(&on_root, ROOT_FALLING_PRICE), (None, None));
    assert_eq!(
        measured_over(&on_root, &ss58(ROOT_FALLING_PRICE)),
        apr_over(0, 0)
    );
}

/// Moves the start of both jobs to `block`, as if they had started there and committed since.
async fn start_jobs_at(store: &Store, block: i32) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query("UPDATE checkpoint SET start_block = $1, start_block_ts = $2")
        .bind(block)
        .bind(block_time(block))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    refresh(store).await;
}

/// An indexer that started at the head 12 hours ago holds the earner's 12 hourly epochs, which
/// is over the minimum of points. The epoch at the job's first block pays for the hour before
/// the span, so it is not a point.
#[tokio::test]
async fn stake_yields_are_null_over_the_12_hours_of_a_start_at_the_head() {
    let store = seeded().await;
    start_jobs_at(&store, HEAD_BLOCK - 12).await;

    let on_subnet = rows(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
    let of_earner = rows(&get(store.clone(), &stakes_of(EARNER)).await.body);
    let on_root = rows(&get(store.clone(), "/v1/subnets/0/stakes").await.body);
    let of_fund = rows(&get(store, &stakes_of(ROOT_FALLING_PRICE)).await.body);

    for hotkey in [EARNER, IDLE, FULL_TAKE, SPARSE] {
        assert_eq!(apy_of(&on_subnet, hotkey), (None, None), "{hotkey:?}");
    }
    assert_eq!(
        measured_over(&on_subnet, &ss58(EARNER)),
        apy_over(43_200, 11)
    );
    assert_eq!(measured_over(&on_subnet, &ss58(IDLE)), apy_over(43_200, 0));
    assert_eq!(apy_at(&of_earner, &MEASURED_NETUID), (None, None));
    assert_eq!(
        measured_over(&of_earner, &MEASURED_NETUID),
        apy_over(43_200, 11)
    );
    // Only the fund's snapshot at the head is inside the 12 hours.
    assert_eq!(apy_of(&on_root, ROOT_FALLING_PRICE), (None, None));
    assert_eq!(
        measured_over(&on_root, &ss58(ROOT_FALLING_PRICE)),
        apr_over(43_200, 1)
    );
    assert_eq!(apy_at(&of_fund, &ROOT), (None, None));
    assert_eq!(measured_over(&of_fund, &ROOT), apr_over(43_200, 1));
}

/// Seven days is the shortest span that gives a value, and the same rows give none a block
/// later in the job's start.
#[tokio::test]
async fn stake_yields_have_a_value_from_a_span_of_7_days() {
    let store = seeded().await;

    start_jobs_at(&store, HEAD_BLOCK - 7 * 24).await;
    let a_week = rows(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
    start_jobs_at(&store, HEAD_BLOCK - 7 * 24 + 1).await;
    let an_hour_short = rows(&get(store, "/v1/subnets/7/stakes").await.body);

    // `1.001^(12 × 31,557,600 / 604,800) − 1`.
    assert_close(apy_of(&a_week, EARNER).0, 0.869_797_234_562_390_1);
    assert_eq!(apy_of(&a_week, IDLE), (Some(0.0), Some(0.0)));
    assert_eq!(measured_over(&a_week, &ss58(EARNER)), apy_over(604_800, 12));
    assert_eq!(apy_of(&an_hour_short, EARNER), (None, None));
    assert_eq!(apy_of(&an_hour_short, IDLE), (None, None));
    assert_eq!(
        measured_over(&an_hour_short, &ss58(EARNER)),
        apy_over(601_200, 12)
    );
}

/// The rows of `seeded()`, and three more earners on the measured subnet whose 12 epochs each
/// pay a different yield: one at a take of 18%, one at a take of 100%, and one at a take of 0
/// that had a stake of 0 at one epoch.
async fn seeded_with_uneven_epochs() -> Store {
    let store = seed().await;
    uneven_epochs(&store).await;
    refresh(&store).await;

    store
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

/// One epoch of `netuid`, `hours_after_head` hours from the head, with no dividend.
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

/// One epoch on `netuid`, `hours_after_head` hours from the head, and what it paid `hotkey`.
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

/// The epochs of `hotkey` on the measured subnet in the 30 days up to the head, as rows.
async fn epochs_in_the_window(store: &Store, hotkey: Hotkey) -> Vec<EpochYield> {
    epochs_in_the_30_days_to(store, hotkey, 0).await
}

/// The epochs of `hotkey` on the measured subnet in the 30 days up to the block `hours` hours
/// after the head, as rows.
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
            nav_tao: Rao::new(nav_tao.try_into().unwrap()),
            shares: shares.parse().unwrap(),
            rate_bits: rate_bits.parse().unwrap(),
        })
        .collect()
}

/// Whether a yield is the case of the APY table that a hotkey of the seed stands for.
type Case = fn(Yield) -> bool;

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
    // The subnet ran 12 hourly epochs, and the job covers the 30 days.
    let (subnet_epochs, window_secs) = (12, THIRTY_DAYS_SECS);

    let on_subnet = rows::<String>(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
    for (hotkey, take, is_the_case) in cases {
        let take = Take::new(u16::try_from(take).unwrap());
        let epochs = epochs_in_the_window(&store, hotkey).await;
        let want = epoch_apy(&EpochWindow {
            earned: epoch_sums(&epochs, take),
            take,
            subnet_epochs,
            window_secs,
        });
        assert!(is_the_case(want), "{hotkey:?}: {want:?}");

        let of_hotkey = rows::<i32>(&get(store.clone(), &stakes_of(hotkey)).await.body);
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
            .any(|epoch| epoch.stake_at_epoch == Alpha::ZERO)
    );

    let on_root = rows::<String>(&get(store.clone(), "/v1/subnets/0/stakes").await.body);
    for (fund, has_an_apr) in [
        (ROOT_FALLING_PRICE, true),
        (ROOT_DUST_REDEMPTION, false),
        (ROOT_EMPTIED_MID_WINDOW, false),
        (ROOT_ZERO_NAV_MID_WINDOW, false),
    ] {
        let snapshots = snapshots_in_the_window(&store, fund).await;
        assert_eq!(snapshots.len(), 11, "{fund:?}");
        let want =
            root_window(&snapshots).and_then(|window| root_apr(&window, THIRTY_DAYS_SECS).net);
        assert_eq!(want.is_some(), has_an_apr, "{fund:?}: {want:?}");

        let of_fund = rows::<i32>(&get(store.clone(), &stakes_of(fund)).await.body);
        for (net, gross) in [apy_of(&on_root, fund), apy_at(&of_fund, &ROOT)] {
            assert_same(net, want);
            assert_eq!(gross, None);
        }
    }
}

/// The rows of `seeded_with_uneven_epochs()`, with 28 more hourly epochs for two of its earners,
/// so that each has 40 epochs of uneven yields in the 40 hours before the head.
async fn seeded_with_40_epochs() -> Store {
    let store = seed().await;
    uneven_epochs(&store).await;
    let mut tx = store.begin().await.unwrap();
    for (nth, hotkey) in [PARTIAL_TAKE_EARNER, ZERO_TAKE_EARNER]
        .into_iter()
        .enumerate()
    {
        let nth = i64::try_from(nth).unwrap() + 1;
        for h in 13..=40 {
            let dividend = 1_000_000 + 91_000 * h * nth;
            let stake_at_epoch = 7_000_000_000 + 1_000_000 * h;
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
    refresh(&store).await;

    store
}

/// The sums are stored, and the window moves with every block. As the checkpoint moves on with
/// no new epoch, the oldest epochs leave the 30 days one by one, and each commit must drop them
/// from the sums. The domain sums the rows of each window here, and both routes must serve its
/// values.
#[tokio::test]
async fn stake_yields_follow_the_window_as_old_epochs_leave_it() {
    let store = seeded_with_40_epochs().await;
    let take = Take::new(u16::try_from(PARTIAL_TAKE_RAW).unwrap());

    // 30 days are 720 hours, so the epoch 40 hours before the head leaves at hour 680.
    for (hours, epochs_left) in [
        (0, 40),
        (679, 40),
        (680, 39),
        (695, 24),
        (709, 10),
        (710, 9),
    ] {
        commit_epochs_at(&store, hours).await;

        let epochs = epochs_in_the_30_days_to(&store, PARTIAL_TAKE_EARNER, hours).await;
        assert_eq!(epochs.len(), epochs_left, "hour {hours}");
        let want = epoch_apy(&EpochWindow {
            earned: epoch_sums(&epochs, take),
            take,
            subnet_epochs: u64::try_from(epochs_left).unwrap(),
            window_secs: THIRTY_DAYS_SECS,
        });
        assert_eq!(want.net.is_some(), epochs_left >= 10, "hour {hours}");
        let on_subnet = rows::<String>(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
        let of_hotkey = rows::<i32>(
            &get(store.clone(), &stakes_of(PARTIAL_TAKE_EARNER))
                .await
                .body,
        );
        for got in [
            yield_at(&on_subnet, &ss58(PARTIAL_TAKE_EARNER)),
            yield_at(&of_hotkey, &MEASURED_NETUID),
        ] {
            assert_same(got.net, want.net);
            assert_same(got.gross, want.gross);
            assert_eq!(
                (got.window_seconds, got.points),
                (THIRTY_DAYS_SECS, u64::try_from(epochs_left).unwrap()),
                "hour {hours}"
            );
        }
        // A hotkey with no dividend earned 0 while the subnet has 10 epochs in the window.
        let idle = (epochs_left >= 10).then_some(0.0);
        assert_eq!(apy_of(&on_subnet, IDLE), (idle, idle), "hour {hours}");
    }
}

/// `checkpoint set` moves the job back, and the rows above the new checkpoint stay. Until the
/// job commits again the span is unknown. Its next commit sums only the epochs up to it.
#[tokio::test]
async fn stake_yields_count_only_the_epochs_up_to_a_checkpoint_that_was_moved_back() {
    let store = seeded().await;
    let two_hours_back = BlockNumber::new(u32::try_from(HEAD_BLOCK - 2).unwrap());

    assert!(
        store
            .rewind_checkpoint("epochs", two_hours_back)
            .await
            .unwrap()
    );
    let moved_back = rows(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
    assert_eq!(apy_of(&moved_back, EARNER), (None, None));
    assert_eq!(yield_at(&moved_back, &ss58(EARNER)).window_seconds, 0);

    commit_epochs_at(&store, -2).await;
    let on_subnet = rows(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
    let of_sparse = rows(&get(store, &stakes_of(SPARSE)).await.body);

    // The earner's epochs of the last hour and of the head are above the checkpoint, which
    // leaves 11 of 0.1%: `1.001^(11 × 12.175) − 1`.
    assert_close(apy_of(&on_subnet, EARNER).0, 0.143_230_563_259_995_06);
    assert_eq!(
        measured_over(&on_subnet, &ss58(EARNER)),
        apy_over(THIRTY_DAYS_SECS, 11)
    );
    assert_eq!(apy_of(&on_subnet, IDLE), (Some(0.0), Some(0.0)));
    assert_eq!(
        measured_over(&of_sparse, &MEASURED_NETUID),
        apy_over(THIRTY_DAYS_SECS, 2)
    );
}

/// The gross sum divides each epoch's yield by `1 − take`, so it is stored for one take. A
/// commit of the `epochs` job after the take changed sums again with the new take.
#[tokio::test]
async fn stake_gross_yields_follow_a_take_that_changed() {
    let store = seeded_with_uneven_epochs().await;
    let before = rows::<String>(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
    let mut tx = store.begin().await.unwrap();
    sqlx::query("UPDATE validator SET take = $1 WHERE hotkey = $2")
        .bind(2 * PARTIAL_TAKE_RAW)
        .bind(PARTIAL_TAKE_EARNER.bytes().as_slice())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    refresh(&store).await;

    let take = Take::new(u16::try_from(2 * PARTIAL_TAKE_RAW).unwrap());
    let epochs = epochs_in_the_window(&store, PARTIAL_TAKE_EARNER).await;
    let want = epoch_apy(&EpochWindow {
        earned: epoch_sums(&epochs, take),
        take,
        subnet_epochs: 12,
        window_secs: THIRTY_DAYS_SECS,
    });
    let after = rows::<String>(&get(store.clone(), "/v1/subnets/7/stakes").await.body);
    let of_hotkey = rows::<i32>(&get(store, &stakes_of(PARTIAL_TAKE_EARNER)).await.body);
    let (net_before, gross_before) = apy_of(&before, PARTIAL_TAKE_EARNER);
    for (net, gross) in [
        apy_of(&after, PARTIAL_TAKE_EARNER),
        apy_at(&of_hotkey, &MEASURED_NETUID),
    ] {
        assert_eq!(net, net_before);
        assert_same(gross, want.gross);
        assert!(
            gross > gross_before,
            "{gross:?} is not above {gross_before:?}"
        );
    }
}

/// The lines of `plan` that read one of `relations` and ran.
fn reads_of<'a>(plan: &'a str, relations: &[&str]) -> Vec<&'a str> {
    plan.lines()
        .filter(|line| relations.iter().any(|relation| line.contains(relation)))
        .filter(|line| line.contains("loops="))
        .collect()
}

/// PostgreSQL plans a prepared statement for its values on the first five runs, and may keep one
/// plan for every value from the sixth. That plan expects one stake. With the price, the
/// checkpoint, the registration, and the span joined to each stake, it read the newest price
/// again for each of them.
#[tokio::test]
async fn subnet_stakes_read_what_the_subnet_shares_once_on_each_of_seven_runs() {
    let (_, url) = db::migrated().await;
    let store = Store::connect(&url, one_connection()).await.unwrap();
    let mut tx = store.begin().await.unwrap();
    checkpoints(&mut tx).await;
    subnet(&mut tx, 1, 0).await;
    for blocks_before_tip in 0..3 {
        price(&mut tx, 1, blocks_before_tip, 2_000_000_000).await;
    }
    sqlx::query(
        "INSERT INTO validator \
             (hotkey, take, weighted_stake, nominators, active_subnets, updated_block) \
         SELECT decode(lpad(to_hex(h), 64, '0'), 'hex'), 0, 0, 0, 0, 1 \
         FROM generate_series(1, 64) h",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO validator_subnet (hotkey, netuid, alpha_stake, updated_block) \
         SELECT decode(lpad(to_hex(h), 64, '0'), 'hex'), n, 1000 + h, 1 \
         FROM generate_series(1, 64) h, generate_series(1, 8) n",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO yield_span (netuid, epochs) VALUES (1, 12)")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = store.begin().await.unwrap();
    sqlx::query("ANALYZE").execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();

    let stakes = store
        .subnet_stakes(NetUid::new(1), Page::first(1_000))
        .await
        .unwrap();
    assert_eq!(stakes.len(), 64);
    assert_eq!(stakes.first().unwrap().price, Some(Rao::new(2_000_000_000)));

    let arguments = "(1, 'epochs', 9223372036854775807, '\\x', 1000)";
    for run in 1..=7 {
        let plan = prepared_plan(&store, "%FROM validator_subnet s%LIMIT $5%", arguments).await;

        let shared = reads_of(
            &plan,
            &[
                "subnet_price",
                "on checkpoint ",
                "on subnet ",
                "on yield_span ",
            ],
        );
        assert!(shared.len() >= 4, "run {run}:\n{plan}");
        for read in shared {
            assert!(read.ends_with("loops=1)"), "run {run}:\n{plan}");
        }
    }
}

/// The job writes a snapshot of every hotkey at a time, so the rows of one hotkey lie on a heap
/// page each. Through an index without the values, a root APR fetched one page per snapshot and
/// then sorted the rows.
#[tokio::test]
async fn root_windows_read_each_hotkey_in_the_index_of_the_primary_key_on_each_of_seven_runs() {
    let (_, url) = db::migrated().await;
    let store = Store::connect(&url, one_connection()).await.unwrap();
    let mut tx = store.begin().await.unwrap();
    checkpoints(&mut tx).await;
    // The order the `baskets` job writes them in, by time.
    sqlx::query(
        "INSERT INTO basket_snapshot (ts, block_number, hotkey, rate_bits, shares, nav_tao) \
         SELECT $1 - s * INTERVAL '6 hours', 100000 - s, decode(lpad(to_hex(h), 64, '0'), 'hex'), \
                1000000 - s, 1000000, 1000000 + h \
         FROM generate_series(0, 139) s, generate_series(1, 48) h \
         ORDER BY s DESC, h",
    )
    .bind(head())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    // A vacuum marks the pages all-visible, as autovacuum does after every 1,000 rows.
    let mut session = PgConnection::connect(&url).await.unwrap();
    sqlx::query("VACUUM ANALYZE basket_snapshot")
        .execute(&mut session)
        .await
        .unwrap();
    session.close().await.unwrap();
    let hotkeys: Vec<Hotkey> = (1..=8)
        .map(|h| {
            let mut hotkey = [0; 32];
            hotkey[31] = h;
            Hotkey::new(hotkey)
        })
        .collect();
    let since = Timestamp(head() - TimeDelta::days(30));
    let anchor = store.checkpoint("baskets").await.unwrap();

    let windows = store.root_windows(&hotkeys, since, &anchor).await.unwrap();
    let snapshots: Vec<u64> = windows.iter().map(|(_, window)| window.snapshots).collect();
    assert_eq!(snapshots, [120; 8]);

    let keys: Vec<String> = (1..=8)
        .map(|h| format!("'\\x{}{h:02x}'", "00".repeat(31)))
        .collect();
    let arguments = format!(
        "(ARRAY[{}]::bytea[], '{}', 100000)",
        keys.join(", "),
        since.0.to_rfc3339()
    );
    for run in 1..=7 {
        let plan = prepared_plan(&store, "%FROM basket_snapshot s%", &arguments).await;

        let chunks = reads_of(&plan, &["basket_snapshot_pkey"]);
        assert!(chunks.len() >= 4, "run {run}:\n{plan}");
        for chunk in chunks {
            assert!(chunk.contains("Index Only Scan"), "run {run}:\n{plan}");
        }
        let fetches: Vec<&str> = plan
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with("Heap Fetches"))
            .collect();
        assert!(
            fetches.iter().all(|line| *line == "Heap Fetches: 0"),
            "run {run}:\n{plan}"
        );
        assert!(!plan.contains("Sort Method"), "run {run}:\n{plan}");
    }
}

/// `ingest` has stopped at `head()`, more than a year before the wall clock. Retention drops
/// rows by the chain time of each job's checkpoint, as the next commit of each job would, and
/// the policies no longer run on their schedule, so every window keeps its rows: the yields,
/// their `window_seconds` and their `points` stay what they were.
#[tokio::test]
async fn a_stopped_ingest_keeps_the_rows_of_the_windows_it_serves() {
    let store = seeded().await;
    let paths = [
        "/v1/subnets/7/stakes".to_owned(),
        stakes_of(ROOT_FALLING_PRICE),
    ];
    let mut before = Vec::new();
    for path in &paths {
        before.push(get(store.clone(), path).await.body);
    }

    for (worker, tables) in [
        ("epochs", &["epoch_dividend", "subnet_epoch"][..]),
        ("baskets", &["basket_snapshot"][..]),
    ] {
        let anchor = store
            .checkpoint(worker)
            .await
            .unwrap()
            .last_block_ts
            .unwrap();
        store.drop_expired(tables, anchor).await.unwrap();
    }
    refresh(&store).await;
    let mut after = Vec::new();
    for path in &paths {
        after.push(get(store.clone(), path).await.body);
    }
    let mut conn = store.begin().await.unwrap();
    let scheduled: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM timescaledb_information.jobs \
         WHERE proc_name = 'policy_retention' AND scheduled",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();

    assert_eq!(after, before);
    assert!(before[1].contains(r#""points":"#), "{}", before[1]);
    assert_eq!(scheduled, 0, "a retention policy runs on the wall clock");
}
