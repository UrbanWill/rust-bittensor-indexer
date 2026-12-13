#![allow(clippy::unwrap_used)]
//! `refresh_stake_yields`: the stored sums behind the epoch APY, against a real database.

use bt_test_support::db as support;

use bt_domain::{Hotkey, NetUid};
use bt_store::{Store, refresh_stake_yields};
use chrono::{DateTime, TimeZone, Utc};

const EARNER: u8 = 1;
const STAKELESS: u8 = 2;
/// A take of 10%, out of 65,535.
const TAKE_RAW: i32 = 6_553;

/// Block `n` is at `12 × n` seconds.
fn block_time(block: i32) -> DateTime<Utc> {
    Utc.timestamp_opt(12 * i64::from(block), 0).unwrap()
}

async fn refresh(store: &Store) {
    let mut tx = store.begin().await.unwrap();
    refresh_stake_yields(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
}

/// The `epochs` job started at block 100 and has committed block 400. Subnet 1 ran epochs at
/// blocks 200 and 300. The earner, at a take of 10%, was paid 1% and then 2%. The other hotkey
/// was paid at block 300 on a stake of 0. Subnet 2 ran no epoch.
async fn seeded() -> Store {
    let (store, _) = support::migrated().await;
    for sql in [
        "INSERT INTO checkpoint \
             (worker, start_block, start_block_ts, last_block, last_block_ts, \
              target_block, blocks_per_sec) \
         VALUES ('epochs', 100, to_timestamp(1200), 400, to_timestamp(4800), 400, 0)",
        "INSERT INTO subnet (netuid, registered_block, seen_block, seen_ts) \
         VALUES (1, 50, 100, to_timestamp(1200)), (2, 60, 100, to_timestamp(1200))",
        "INSERT INTO validator \
             (hotkey, take, weighted_stake, nominators, active_subnets, updated_block) \
         VALUES (decode(repeat('01', 32), 'hex'), 6553, 0, 0, 0, 1)",
        "INSERT INTO subnet_epoch (ts, block_number, netuid) \
         VALUES (to_timestamp(2400), 200, 1), (to_timestamp(3600), 300, 1)",
        "INSERT INTO epoch_dividend (ts, block_number, netuid, hotkey, dividend, stake_at_epoch) \
         VALUES (to_timestamp(2400), 200, 1, decode(repeat('01', 32), 'hex'), 10, 1000), \
                (to_timestamp(3600), 300, 1, decode(repeat('01', 32), 'hex'), 20, 1000), \
                (to_timestamp(3600), 300, 1, decode(repeat('02', 32), 'hex'), 5, 0)",
    ] {
        support::execute(&store, sql).await;
    }

    store
}

type Sums = (i32, Vec<u8>, i32, f64, Option<f64>, i32);
type SpanRow = (i32, i32, Option<DateTime<Utc>>, Option<DateTime<Utc>>);

async fn sums(store: &Store) -> Vec<Sums> {
    let mut tx = store.begin().await.unwrap();
    sqlx::query_as(
        "SELECT netuid, hotkey, epochs, log_growth, log_growth_gross, take \
         FROM stake_yield ORDER BY netuid, hotkey",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap()
}

async fn spans(store: &Store) -> Vec<SpanRow> {
    let mut tx = store.begin().await.unwrap();
    sqlx::query_as(
        "SELECT netuid, epochs, first_epoch_ts, last_epoch_ts FROM yield_span ORDER BY netuid",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap()
}

/// The row versions of both tables. A row that is written again gets a new version.
async fn versions(store: &Store) -> Vec<String> {
    let mut tx = store.begin().await.unwrap();
    sqlx::query_scalar(
        "SELECT 'stake_yield ' || ctid::text || ' ' || xmin::text FROM stake_yield \
         UNION ALL SELECT 'yield_span ' || ctid::text || ' ' || xmin::text FROM yield_span \
         ORDER BY 1",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap()
}

#[track_caller]
fn assert_close(got: f64, want: f64) {
    assert!(
        (got - want).abs() <= 1e-12 * want.abs(),
        "{got} is not {want}"
    );
}

#[tokio::test]
async fn a_refresh_stores_the_sums_of_every_paid_hotkey_and_the_epochs_of_every_subnet() {
    let store = seeded().await;

    refresh(&store).await;

    let sums = sums(&store).await;
    let hotkeys: Vec<(i32, &[u8], i32, i32)> = sums
        .iter()
        .map(|(netuid, hotkey, epochs, _, _, take)| (*netuid, hotkey.as_slice(), *epochs, *take))
        .collect();
    assert_eq!(
        hotkeys,
        [
            (1, [EARNER; 32].as_slice(), 2, TAKE_RAW),
            (1, [STAKELESS; 32].as_slice(), 1, 0),
        ]
    );
    let kept = 1.0 - f64::from(TAKE_RAW) / 65_535.0;
    assert_close(sums[0].3, 1.01_f64.ln() + 1.02_f64.ln());
    assert_close(
        sums[0].4.unwrap(),
        (1.0 + 0.01 / kept).ln() + (1.0 + 0.02 / kept).ln(),
    );
    // A dividend on a stake of 0 is an earning epoch with a yield of 0.
    assert_eq!((sums[1].3, sums[1].4), (0.0, Some(0.0)));
    assert_eq!(
        spans(&store).await,
        [
            (1, 2, Some(block_time(200)), Some(block_time(300))),
            (2, 0, None, None),
        ]
    );
}

/// The refresh plans its sums for each subnet, and gives the rest of the caller's transaction
/// back the plan cache mode it had.
#[tokio::test]
async fn a_refresh_leaves_the_plan_cache_mode_of_the_transaction_as_it_found_it() {
    let store = seeded().await;
    let mut tx = store.begin().await.unwrap();
    sqlx::query("SET LOCAL plan_cache_mode = force_generic_plan")
        .execute(&mut *tx)
        .await
        .unwrap();

    refresh_stake_yields(&mut tx).await.unwrap();
    let mode: String = sqlx::query_scalar("SHOW plan_cache_mode")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(mode, "force_generic_plan");
    assert_eq!(spans(&store).await.len(), 2);
}

#[tokio::test]
async fn a_second_refresh_writes_no_row() {
    let store = seeded().await;
    refresh(&store).await;
    let (sums_once, versions_once) = (sums(&store).await, versions(&store).await);

    refresh(&store).await;

    assert_eq!(sums_once.len(), 2);
    assert_eq!(sums(&store).await, sums_once);
    assert_eq!(versions(&store).await, versions_once);
}

/// A commit that moves the checkpoint on changes no sum while no epoch enters or leaves a span.
#[tokio::test]
async fn a_refresh_after_a_block_with_no_epoch_writes_no_row() {
    let store = seeded().await;
    refresh(&store).await;
    let versions_once = versions(&store).await;

    support::execute(
        &store,
        "UPDATE checkpoint SET last_block = 401, last_block_ts = to_timestamp(4812)",
    )
    .await;
    refresh(&store).await;

    assert_eq!(versions(&store).await, versions_once);
}

#[tokio::test]
async fn a_refresh_sums_again_the_one_subnet_that_ran_a_new_epoch() {
    let store = seeded().await;
    support::execute(
        &store,
        "INSERT INTO subnet_epoch (ts, block_number, netuid) VALUES (to_timestamp(4200), 350, 2)",
    )
    .await;
    refresh(&store).await;
    let versions_once = versions(&store).await;

    for sql in [
        "INSERT INTO subnet_epoch (ts, block_number, netuid) VALUES (to_timestamp(4812), 401, 1)",
        "INSERT INTO epoch_dividend (ts, block_number, netuid, hotkey, dividend, stake_at_epoch) \
         VALUES (to_timestamp(4812), 401, 1, decode(repeat('01', 32), 'hex'), 30, 1000)",
        "UPDATE checkpoint SET last_block = 401, last_block_ts = to_timestamp(4812)",
    ] {
        support::execute(&store, sql).await;
    }
    refresh(&store).await;

    let sums = sums(&store).await;
    assert_eq!(sums[0].2, 3);
    assert_close(sums[0].3, 1.01_f64.ln() + 1.02_f64.ln() + 1.03_f64.ln());
    assert_eq!(
        spans(&store).await,
        [
            (1, 3, Some(block_time(200)), Some(block_time(401))),
            (2, 1, Some(block_time(350)), Some(block_time(350))),
        ]
    );
    let versions = versions(&store).await;
    let kept: Vec<&String> = versions
        .iter()
        .filter(|version| versions_once.contains(version))
        .collect();
    assert_eq!(kept.len(), 1, "{versions:?}");
    assert!(kept[0].starts_with("yield_span"), "{versions:?}");
}

/// A checkpoint row with no `start_block_ts` gives no span, so there is nothing to sum over.
#[tokio::test]
async fn a_refresh_writes_nothing_while_the_start_time_of_the_job_is_unknown() {
    let store = seeded().await;
    support::execute(&store, "UPDATE checkpoint SET start_block_ts = NULL").await;

    refresh(&store).await;

    assert_eq!(sums(&store).await, []);
    assert_eq!(spans(&store).await, []);
}

/// The gross sum divides by the take the refresh read. Between a commit of `validators` with a
/// new take and the next commit of `epochs`, the sum does not fit the take, so neither route
/// serves a gross value for it.
#[tokio::test]
async fn a_gross_sum_of_another_take_than_the_validator_s_is_not_served() {
    let store = seeded().await;
    refresh(&store).await;
    support::execute(
        &store,
        "INSERT INTO validator_subnet (hotkey, netuid, alpha_stake, updated_block) \
         VALUES (decode(repeat('01', 32), 'hex'), 1, 1000, 1)",
    )
    .await;
    let hotkey = Hotkey::new([EARNER; 32]);
    let gross = |stakes: Vec<bt_store::Stake>| -> Vec<Option<f64>> {
        stakes
            .iter()
            .map(|stake| {
                let earned = stake.epochs.and_then(|epochs| epochs.earned);
                earned.and_then(|earned| earned.log_growth_gross)
            })
            .collect()
    };
    let before = gross(store.hotkey_stakes(hotkey).await.unwrap());

    support::execute(&store, "UPDATE validator SET take = 13107").await;
    let of_hotkey = gross(store.hotkey_stakes(hotkey).await.unwrap());
    let page = bt_store::Page {
        after: None,
        limit: 10,
    };
    let of_subnet = gross(store.subnet_stakes(NetUid::new(1), page).await.unwrap());

    assert_eq!(before.len(), 1);
    assert!(before[0].is_some(), "{before:?}");
    assert_eq!(of_hotkey, [None]);
    assert_eq!(of_subnet, [None]);
}
